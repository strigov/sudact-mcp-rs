//! Сборка приложения: хранилище, клиент sudact, источник, сценарии, выборка.
//!
//! Все общие части создаются один раз и передаются дальше клонами `Arc`
//! (при работе без состояния обработчик MCP создаётся на каждый запрос).

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use chrono::{NaiveDate, Utc};

use crate::assets::Profile;
use crate::config::{GlobalArgs, ToolGroup};
use crate::domain::Dicts;
use crate::export::{ExportConfig, LinkStore, LiveJobs};
use crate::parse;
use crate::sampling::{Sampler, SamplerConfig, SamplerDeps};
use crate::services::{
    JobRowsFn, JobsSummaryFn, Services, ServicesConfig, ServicesDeps, SudactSource,
};
use crate::store::{Store, StoreConfig};
use crate::upstream::{Interpreters, SudactClient, Upstream, UpstreamConfig};

/// Имя файла базы в каталоге данных.
pub const DB_FILE: &str = "sudact.sqlite3";

/// Ключ `meta` для суточного счётчика запросов: `ГГГГ-ММ-ДД:N`.
const META_DAILY: &str = "daily_requests";

/// Срок жизни страниц выдачи в памяти (architecture.md, 7).
pub const PAGE_CACHE_TTL: Duration = Duration::from_secs(30 * 60);

/// Срок ответа диалогового инструмента (architecture.md, 11).
pub const DIALOG_DEADLINE: Duration = Duration::from_secs(60);

/// Собранное приложение.
#[derive(Clone)]
pub struct App {
    pub store: Store,
    pub client: SudactClient,
    pub source: SudactSource,
    pub services: Services,
    pub sampler: Sampler,
    pub dicts: Arc<Dicts>,
    /// Доставка `sudact_export` (папка или ссылки).
    pub export: ExportConfig,
}

/// Имена инструментов включённых групп (architecture.md, 8.1).
pub fn tool_names(groups: &[ToolGroup]) -> Vec<String> {
    let mut v = Vec::new();
    for g in groups {
        let names: &[&str] = match g {
            ToolGroup::Core => &[
                "sudact_search",
                "sudact_get_decision",
                "sudact_find_case",
                "sudact_find_court",
                "sudact_list_filters",
                "sudact_export",
            ],
            ToolGroup::Stats => &[
                "sudact_find_candidates",
                "sudact_sample_start",
                "sudact_sample_status",
                "sudact_sample_rows",
            ],
            ToolGroup::Service => &["sudact_status", "sudact_guide"],
        };
        for n in names {
            if !v.iter().any(|x: &String| x == n) {
                v.push((*n).to_string());
            }
        }
    }
    v
}

fn load_dicts(g: &GlobalArgs) -> anyhow::Result<Arc<Dicts>> {
    Ok(Arc::new(match &g.dicts_file {
        Some(p) => {
            let s = std::fs::read_to_string(p)
                .with_context(|| format!("не прочитан файл справочников {}", p.display()))?;
            Dicts::from_json(&s).context("файл справочников не разобран")?
        }
        None => Dicts::embedded().clone(),
    }))
}

/// Настройки клиента sudact из командной строки.
pub fn upstream_config(g: &GlobalArgs) -> UpstreamConfig {
    let d = UpstreamConfig::default();
    UpstreamConfig {
        proxy: g.upstream_proxy.clone(),
        user_agent: g.user_agent.clone().unwrap_or(d.user_agent.clone()),
        rate_per_sec: g.rate_per_sec,
        daily_cap: g.daily_cap,
        sync_fallback: g.sync_fallback,
        ..d
    }
}

/// Открывает хранилище в каталоге данных (или в памяти).
pub fn open_store(g: &GlobalArgs) -> anyhow::Result<Store> {
    let path = g.data_dir.as_ref().map(|d| d.join(DB_FILE));
    let cfg = StoreConfig {
        doc_cache_enabled: !g.no_doc_cache,
        ..StoreConfig::default()
    };
    Store::open(path.as_deref(), cfg).context("хранилище не открылось")
}

impl App {
    /// Собирает приложение; выгрузка — папкой в `./sudact-export`.
    pub async fn build(
        g: &GlobalArgs,
        profile: Profile,
        tools: Vec<String>,
    ) -> anyhow::Result<App> {
        App::build_with_export(g, profile, tools, ExportConfig::default()).await
    }

    /// Собирает приложение с заданной доставкой выгрузки (`sudact_export`).
    pub async fn build_with_export(
        g: &GlobalArgs,
        profile: Profile,
        tools: Vec<String>,
        export: ExportConfig,
    ) -> anyhow::Result<App> {
        let dicts = load_dicts(g)?;
        let store = open_store(g)?;
        let client = SudactClient::new(
            upstream_config(g),
            Interpreters {
                ajax: parse::interpret_ajax,
                sync: parse::interpret_sync,
            },
        )?;
        restore_daily(&store, &client).await;

        let source = SudactSource::new(client.clone(), store.clone(), PAGE_CACHE_TTL);
        let upstream: Arc<dyn Upstream> = Arc::new(source.clone());

        let daily_cap = g.daily_cap;
        let c2 = client.clone();
        let sampler = Sampler::new(SamplerDeps {
            cfg: SamplerConfig {
                job_max_requests: g.job_max_requests,
                rate_per_sec: g.rate_per_sec,
                ..SamplerConfig::default()
            },
            upstream: upstream.clone(),
            store: store.clone(),
            dicts: dicts.clone(),
            daily_remaining: Arc::new(move || daily_cap.saturating_sub(c2.daily_snapshot().1)),
            now: None,
        });

        if let ExportConfig::Link(links) = &export {
            // Задание удалено этим процессом — его выгрузки по ссылке сразу прочь.
            let (links, st) = (links.clone(), store.clone());
            sampler.on_jobs_removed(Arc::new(move || {
                let (links, st) = (links.clone(), st.clone());
                Box::pin(async move { sweep_exports(&links, &st).await })
            }));
        }

        let s2 = sampler.clone();
        let jobs_summary: JobsSummaryFn = Arc::new(move || {
            let s = s2.clone();
            Box::pin(async move { s.summary().await })
        });
        let s3 = sampler.clone();
        let job_rows: JobRowsFn = Arc::new(move |job_id, max| {
            let s = s3.clone();
            Box::pin(async move { s.export_rows(&job_id, max).await })
        });
        let services = Services::new(ServicesDeps {
            cfg: ServicesConfig {
                profile,
                tools,
                deadline: DIALOG_DEADLINE,
                export: export.clone(),
            },
            upstream,
            source: Some(source.clone()),
            store: store.clone(),
            dicts: dicts.clone(),
            jobs_summary: Some(jobs_summary),
            job_rows: Some(job_rows),
        });

        Ok(App {
            store,
            client,
            source,
            services,
            sampler,
            dicts,
            export,
        })
    }

    /// Фоновые работы сервера: обслуживание хранилища, сохранение суточного
    /// счётчика, продолжение незавершённых заданий, удаление истёкших
    /// выгрузок по ссылке и выгрузок удалённых заданий (при запуске и каждые
    /// 10 минут).
    pub fn spawn_background(&self) {
        self.store.spawn_maintenance(Duration::from_secs(3600));
        if let ExportConfig::Link(links) = &self.export {
            spawn_export_cleanup(links.clone(), self.store.clone());
        }
        // Ручка — лишь ожидание завершения уже начатых заданий; сам обработчик
        // заданий живёт, пока жив `Sampler`.
        drop(self.sampler.resume_pending());
        let store = self.store.clone();
        let client = self.client.clone();
        tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_secs(60));
            loop {
                t.tick().await;
                persist_daily(&store, &client).await;
            }
        });
    }

    /// Остановка: сохраняет суточный счётчик. У базы в памяти задания
    /// пропадают вместе с процессом — их выгрузки по ссылке удаляются тоже.
    pub async fn shutdown(&self) {
        persist_daily(&self.store, &self.client).await;
        if let ExportConfig::Link(links) = &self.export
            && self.store.is_memory()
        {
            drop_all_job_exports(links, &self.store).await;
        }
    }
}

/// Обслуживание выгрузок по ссылке ([`LinkStore::cleanup_with`]): истёкшие и
/// брошенные наборы, выгрузки удалённых и пересозданных заданий этой базы,
/// потолок объёма. Задания не прочитались — только сроки и объём. В журнал —
/// только числа.
pub async fn sweep_exports(links: &LinkStore, store: &Store) {
    let live = match crate::sampling::live_export_jobs(store, Utc::now()).await {
        Ok(l) => Some(l),
        Err(e) => {
            tracing::warn!(error = %e, "выгрузки: задания не прочитаны, выгрузки удалённых заданий не проверены");
            None
        }
    };
    let l = links.clone();
    match tokio::task::spawn_blocking(move || l.cleanup_with(Utc::now(), live.as_ref())).await {
        Ok(Ok(st)) if st.expired + st.orphaned + st.evicted > 0 => tracing::info!(
            expired = st.expired,
            orphaned = st.orphaned,
            evicted = st.evicted,
            kept = st.kept,
            bytes = st.bytes,
            "выгрузки: обслуживание"
        ),
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::warn!(error = %e, "выгрузки: обслуживание не выполнено"),
        Err(e) => tracing::warn!(error = %e, "выгрузки: задача обслуживания сорвалась"),
    }
}

/// Удаляет все выгрузки заданий базы `store` (база в памяти при остановке).
async fn drop_all_job_exports(links: &LinkStore, store: &Store) {
    let id = match store.instance_id().await {
        Ok(id) => id,
        Err(e) => {
            tracing::warn!(error = %e, "выгрузки заданий не удалены: номер базы не прочитан");
            return;
        }
    };
    let none = LiveJobs {
        store: id,
        keys: Default::default(),
        as_of: Utc::now(),
    };
    let l = links.clone();
    match tokio::task::spawn_blocking(move || l.drop_orphans(&none)).await {
        Ok(Ok(n)) if n > 0 => {
            tracing::info!(orphaned = n, "выгрузки заданий удалены при остановке")
        }
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::warn!(error = %e, "выгрузки заданий не удалены при остановке"),
        Err(e) => tracing::warn!(error = %e, "выгрузки: задача удаления сорвалась"),
    }
}

/// Обслуживает выгрузки по ссылке сразу и затем каждые
/// [`CLEANUP_EVERY`](crate::export::CLEANUP_EVERY) ([`sweep_exports`]).
fn spawn_export_cleanup(links: LinkStore, store: Store) {
    tokio::spawn(async move {
        let mut t = tokio::time::interval(crate::export::CLEANUP_EVERY);
        loop {
            t.tick().await;
            sweep_exports(&links, &store).await;
        }
    });
}

async fn restore_daily(store: &Store, client: &SudactClient) {
    let Ok(Some(v)) = store.get_meta(META_DAILY).await else {
        return;
    };
    let Some((d, n)) = v.split_once(':') else {
        return;
    };
    let (Ok(date), Ok(count)) = (NaiveDate::parse_from_str(d, "%Y-%m-%d"), n.parse::<u32>()) else {
        return;
    };
    if date == Utc::now().date_naive() {
        client.restore_daily_count(date, count);
    }
}

async fn persist_daily(store: &Store, client: &SudactClient) {
    let (date, count) = client.daily_snapshot();
    if let Err(e) = store
        .set_meta(META_DAILY, &format!("{}:{count}", date.format("%Y-%m-%d")))
        .await
    {
        tracing::warn!(error = %e, "суточный счётчик не сохранён");
    }
}
