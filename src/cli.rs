//! Команды командной строки: `serve`, `search`, `get`, `export`,
//! `build-dicts`, `capture-fixtures`, `doctor`, `jobs`, `hash-token`, `share-url`,
//! `service`.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use chrono::Utc;
use rmcp::ServiceExt;
use tokio_util::sync::CancellationToken;

use crate::api::{CanaryRecord, DecisionInput, ExportInput, Proceeding, Scope, SearchInput, View};
use crate::app::{App, tool_names};
use crate::assets::Profile;
use crate::config::{
    BuildDictsArgs, CaptureArgs, Cli, Command, DoctorArgs, ExportArgs, GetArgs, HashTokenArgs,
    JobsAction, JobsArgs, SearchArgs, ServeArgs, ServiceAction, ToolGroup, Transport,
};
use crate::domain::{
    Dicts, DocId, DocRef, EntityId, EntityKind, EntityRef, PARSER_VERSION, Priority, SearchRequest,
    Section, SiteQuery,
};
use crate::export::{DEFAULT_CAP_BYTES, DEFAULT_EXPORT_DIR, ExportConfig, LinkStore};
use crate::http::{self, BearerCheck, HttpConfig, ReadyReport};
use crate::mcp::render::Render;
use crate::mcp::{McpConfig, SudactMcp, profile_from_arg};
use crate::parse;
use crate::upstream::{AutocompleteKind, PageTarget, SudactClient};

/// Точка входа после разбора аргументов.
pub async fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Command::Serve(a) => serve(&cli.global, a).await,
        Command::Search(a) => search(&cli.global, a).await,
        Command::Get(a) => get(&cli.global, a).await,
        Command::BuildDicts(a) => build_dicts(&cli.global, a).await,
        Command::CaptureFixtures(a) => capture(&cli.global, a).await,
        Command::Doctor(a) => doctor(&cli.global, a).await,
        Command::Jobs(a) => jobs(&cli.global, a).await,
        Command::Export(a) => export(&cli.global, a).await,
        Command::HashToken(a) => hash_token(a),
        Command::ShareUrl(a) => share_url(&cli.global, a),
        Command::Service(s) => match s.action {
            ServiceAction::Install(a) => crate::service::install(&cli.global, a).await,
            ServiceAction::Uninstall(a) => crate::service::uninstall(&cli.global, a),
            ServiceAction::Status => crate::service::status(&cli.global).await,
            ServiceAction::Run => {
                let (g, a) = crate::service::run_args(&cli.global).await?;
                serve(&g, a).await
            }
        },
    }
}

fn all_groups() -> Vec<ToolGroup> {
    vec![ToolGroup::Core, ToolGroup::Stats, ToolGroup::Service]
}

/// Внешний адрес для ссылок на выгрузки: `--public-url` или
/// `https://<первый --public-host>`; иначе `None` (выгрузка по HTTP откажет).
fn public_base(a: &ServeArgs) -> anyhow::Result<Option<String>> {
    if let Some(u) = a
        .public_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        let ok = url::Url::parse(u)
            .ok()
            .is_some_and(|p| matches!(p.scheme(), "https" | "http") && p.host_str().is_some());
        if !ok {
            bail!("--public-url: ожидается адрес вида https://mcp.example.ru, получено «{u}»");
        }
        return Ok(Some(u.trim_end_matches('/').to_string()));
    }
    Ok(a.public_hosts
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .find(|h| !h.is_empty())
        .map(|h| format!("https://{h}")))
}

/// Каталог выгрузок по ссылке: `--export-dir`, иначе `<data-dir>/exports`,
/// без каталога данных — постоянный каталог во временном каталоге системы
/// ([`links::temp_root`](crate::export::links::temp_root)): после перезапуска
/// обслуживание находит и удаляет наборы прежнего процесса.
fn link_root(
    export_dir: Option<&Path>,
    data_dir: Option<&Path>,
) -> anyhow::Result<std::path::PathBuf> {
    Ok(match (export_dir, data_dir) {
        (Some(d), _) => crate::export::files::absolute(d)
            .with_context(|| format!("каталог выгрузок {}", d.display()))?,
        (None, Some(d)) => d.join("exports"),
        (None, None) => crate::export::links::temp_root(),
    })
}

/// Доставка `sudact_export` по транспорту: stdio — папка (`--export-dir` или
/// `./sudact-export`, путь от рабочего каталога процесса); HTTP — ссылки, наборы
/// в каталоге [`link_root`].
fn export_config(g: &crate::config::GlobalArgs, a: &ServeArgs) -> anyhow::Result<ExportConfig> {
    Ok(match a.transport {
        Transport::Stdio => {
            let dir = a
                .export_dir
                .clone()
                .unwrap_or_else(|| std::path::PathBuf::from(DEFAULT_EXPORT_DIR));
            ExportConfig::Files {
                dir: crate::export::files::absolute(&dir)
                    .with_context(|| format!("каталог выгрузок {}", dir.display()))?,
            }
        }
        Transport::Http => {
            let root = link_root(a.export_dir.as_deref(), g.data_dir.as_deref())?;
            let base = public_base(a)?;
            if base.is_none() {
                tracing::warn!(
                    "не задан ни --public-url, ни --public-host: sudact_export по HTTP будет отвечать ошибкой"
                );
            }
            ExportConfig::Link(LinkStore::new(
                root,
                base,
                Duration::from_secs(a.export_ttl_hours.saturating_mul(3600)),
                DEFAULT_CAP_BYTES,
            ))
        }
    })
}

/// Секрет пути локального HTTP-режима: явный `--secret-path` или созданный
/// в каталоге данных (architecture.md, 12.5).
fn local_secret(g: &crate::config::GlobalArgs, explicit: Option<&str>) -> anyhow::Result<String> {
    if let Some(s) = explicit {
        http::validate_secret(s).map_err(anyhow::Error::msg)?;
        return Ok(s.trim().to_string());
    }
    match &g.data_dir {
        Some(d) => http::local::load_or_create_secret(d)
            .with_context(|| format!("секрет локального HTTP-режима в {}", d.display())),
        None => {
            tracing::warn!(
                "не задан --data-dir: секрет пути новый при каждом запуске, ссылку коннектора придётся менять"
            );
            Ok(crate::export::random_hex(32)?)
        }
    }
}

/// Имена, разрешённые в `Host` и `Origin`: `--public-host` и имя из `--public-url`.
fn allowed_public_hosts(a: &ServeArgs) -> Vec<String> {
    let mut hosts = a.public_hosts.clone();
    if let Some(h) = a
        .public_url
        .as_deref()
        .and_then(http::local::public_url_host)
        && !hosts.iter().any(|x| x.trim().eq_ignore_ascii_case(&h))
    {
        hosts.push(h);
    }
    hosts
}

/// Проверка готовности для `/readyz`: хранилище и источник.
fn ready_fn(app: &App) -> http::ReadyFn {
    let store = app.store.clone();
    let client = app.client.clone();
    Arc::new(move || {
        let store = store.clone();
        let client = client.clone();
        Box::pin(async move {
            let st = store.stats().await;
            let up = serde_json::to_value(client.status()).unwrap_or_default();
            match st {
                Ok(s) => ReadyReport {
                    ready: true,
                    details: serde_json::json!({ "store": s, "upstream": up }),
                },
                Err(e) => ReadyReport {
                    ready: false,
                    details: serde_json::json!({ "store_error": e.to_string(), "upstream": up }),
                },
            }
        })
    })
}

async fn serve(g: &crate::config::GlobalArgs, a: ServeArgs) -> anyhow::Result<()> {
    let profile: Profile = profile_from_arg(a.profile);
    // Локальный HTTP-режим: только петлевой адрес, секрет — из каталога данных.
    let local_secret = if a.local_http {
        if !a.listen.ip().is_loopback() {
            bail!(
                "--local-http слушает только петлевой адрес (127.0.0.1 или ::1), а задан {}; наружу сервер выводит туннель",
                a.listen
            );
        }
        Some(local_secret(g, a.secret_path.as_deref())?)
    } else {
        None
    };
    let connector_url = local_secret
        .as_deref()
        .map(|s| http::local::connector_url(a.public_url.as_deref(), a.listen, s));
    let export = export_config(g, &a)?;
    if let ExportConfig::Link(l) = &export
        && a.export_dir.is_none()
        && g.data_dir.is_none()
    {
        // Имя во временном каталоге предсказуемо: каталог — только свой и закрытый.
        crate::export::links::prepare_private_root(l.root()).with_context(|| {
            format!(
                "каталог выгрузок {} не подходит; задайте --export-dir или --data-dir",
                l.root().display()
            )
        })?;
    }
    let app = App::build_with_export(g, profile, tool_names(&a.tools), export).await?;
    app.spawn_background();

    let instructions_override = match &a.instructions_file {
        Some(p) => Some(
            std::fs::read_to_string(p)
                .with_context(|| format!("не прочитан файл инструкций {}", p.display()))?,
        ),
        None => None,
    };
    let mcp = SudactMcp::new(
        app.services.clone(),
        app.sampler.clone(),
        McpConfig {
            profile,
            tools: a.tools.clone(),
            instructions_override,
            structured_output: a.structured_output,
            connector_url,
        },
    );

    let ct = CancellationToken::new();
    spawn_signal_handler(ct.clone());

    match a.transport {
        Transport::Stdio => {
            tracing::info!("MCP по stdio");
            // Локальный HTTP-режим рядом со stdio: тот же процесс, общие очередь
            // и выключатель. Порт занят — stdio работает дальше без HTTP.
            let http_task = local_secret.map(|secret| {
                let cfg = HttpConfig {
                    listen: a.listen,
                    public_hosts: allowed_public_hosts(&a),
                    bearer: BearerCheck::default(),
                    secret_path: Some(secret),
                    insecure_no_auth: false,
                    exports: None,
                };
                let factory_mcp = mcp.clone();
                let router =
                    http::router(move || Ok(factory_mcp.clone()), &cfg, ready_fn(&app), ct.clone());
                let ct = ct.clone();
                tokio::spawn(async move {
                    tracing::info!(listen = %cfg.listen, "локальный HTTP-режим для туннеля");
                    if let Err(e) = http::serve(router, cfg.listen, ct).await {
                        tracing::error!(error = %format!("{e:#}"), "локальный HTTP-режим не запустился; stdio работает");
                    }
                })
            });
            // Сигнал остановки действует и во время рукопожатия. Чтение stdin
            // отменить нельзя; процесс не ждёт его при выходе (main.rs).
            let running = tokio::select! {
                r = mcp.serve(rmcp::transport::stdio()) => r.context("сервер MCP не запустился")?,
                _ = ct.cancelled() => {
                    if let Some(t) = http_task { let _ = t.await; }
                    app.shutdown().await;
                    return Ok(());
                }
            };
            tokio::select! {
                r = running.waiting() => { r?; }
                _ = ct.cancelled() => {}
            }
            // Клиент закрыл stdio — HTTP-режим уходит вместе с ним.
            ct.cancel();
            if let Some(t) = http_task {
                let _ = t.await;
            }
        }
        Transport::Http => {
            let hashes = http::parse_token_hashes(&a.token_hashes).map_err(anyhow::Error::msg)?;
            let secret_path = match local_secret {
                Some(s) => Some(s),
                None => {
                    if let Some(s) = &a.secret_path {
                        http::validate_secret(s).map_err(anyhow::Error::msg)?;
                    }
                    a.secret_path.clone()
                }
            };
            if hashes.is_empty() && secret_path.is_none() && !a.insecure_no_auth {
                bail!(
                    "не задан ни один вход: укажите SUDACT_TOKEN_HASHES и/или SUDACT_SECRET_PATH"
                );
            }
            let public_hosts = allowed_public_hosts(&a);
            if public_hosts.is_empty() && !a.local_http {
                tracing::warn!(
                    "не задан --public-host: за обратным прокси запросы с публичным Host получат 403"
                );
            }
            let cfg = HttpConfig {
                listen: a.listen,
                public_hosts,
                bearer: BearerCheck::new(hashes),
                secret_path,
                insecure_no_auth: a.insecure_no_auth,
                exports: match &app.export {
                    ExportConfig::Link(l) => Some(l.clone()),
                    ExportConfig::Files { .. } => None,
                },
            };
            let factory_mcp = mcp.clone();
            let router = http::router(
                move || Ok(factory_mcp.clone()),
                &cfg,
                ready_fn(&app),
                ct.clone(),
            );
            http::serve(router, cfg.listen, ct.clone()).await?;
        }
    }
    app.shutdown().await;
    Ok(())
}

/// `share-url`: ссылка для коннектора в локальном HTTP-режиме.
fn share_url(g: &crate::config::GlobalArgs, a: crate::config::ShareUrlArgs) -> anyhow::Result<()> {
    if a.secret_path.is_none() && g.data_dir.is_none() {
        bail!(
            "нужен каталог данных (--data-dir или SUDACT_DATA_DIR) — тот же, что у сервера: секрет лежит в нём"
        );
    }
    let secret = local_secret(g, a.secret_path.as_deref())?;
    println!(
        "{}",
        http::local::connector_url(a.public_url.as_deref(), a.listen, &secret)
    );
    if a.public_url.is_none() {
        eprintln!(
            "это адрес на этом компьютере; для claude.ai и ChatGPT укажите адрес туннеля: --public-url https://…"
        );
    }
    Ok(())
}

/// SIGTERM или SIGINT — плавная остановка (`ct`); повторный сигнал — выход
/// сразу: обработчик заменил действие сигнала по умолчанию, и без этого
/// зависшую остановку прервал бы только SIGKILL.
fn spawn_signal_handler(ct: CancellationToken) {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            let mut term =
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                    Ok(s) => s,
                    Err(_) => {
                        let _ = tokio::signal::ctrl_c().await;
                        ct.cancel();
                        let _ = tokio::signal::ctrl_c().await;
                        std::process::exit(130);
                    }
                };
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            tracing::info!("получен сигнал остановки");
            ct.cancel();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("получен сигнал остановки");
            ct.cancel();
            let _ = tokio::signal::ctrl_c().await;
        }
        tracing::warn!("повторный сигнал остановки: выход без ожидания");
        std::process::exit(130);
    });
}

fn print_json<T: serde::Serialize>(v: &T) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

async fn search(g: &crate::config::GlobalArgs, a: SearchArgs) -> anyhow::Result<()> {
    let app = App::build(g, Profile::None, tool_names(&all_groups())).await?;
    let scope: Scope = serde_json::from_value(serde_json::Value::String(a.scope.clone()))
        .with_context(|| format!("неизвестная область поиска: {}", a.scope))?;
    let proceeding: Option<Proceeding> = a
        .proceeding
        .as_ref()
        .map(|p| {
            serde_json::from_value(serde_json::Value::String(p.clone()))
                .with_context(|| format!("неизвестный вид производства: {p}"))
        })
        .transpose()?;
    let input = SearchInput {
        query: a.query,
        scope: Some(scope),
        article: a.article,
        proceeding,
        case_number: a.case_number,
        date_from: a.date_from,
        date_to: a.date_to,
        area: a.area,
        court: a.court,
        judge: a.judge,
        instance: a.instance,
        limit: a.limit,
        cursor: a.cursor,
    };
    let out = app.services.search(input, CancellationToken::new()).await;
    app.shutdown().await;
    match out {
        Ok(o) => {
            if a.json {
                print_json(&o)
            } else {
                println!("{}", o.render());
                Ok(())
            }
        }
        Err(e) => {
            print_json(&e)?;
            bail!("поиск не выполнен: {}", e.message)
        }
    }
}

async fn get(g: &crate::config::GlobalArgs, a: GetArgs) -> anyhow::Result<()> {
    let app = App::build(g, Profile::None, tool_names(&all_groups())).await?;
    let view: View = serde_json::from_value(serde_json::Value::String(a.view.clone()))
        .with_context(|| format!("неизвестный режим чтения: {}", a.view))?;
    let section = match &a.section {
        Some(s) => Some(s.parse::<Section>().map_err(anyhow::Error::msg)?),
        None => None,
    };
    let input = DecisionInput {
        url_or_id: a.url_or_id,
        section,
        view: Some(view),
        offset: a.offset,
        max_chars: a.max_chars,
        find: a.find,
        whole_word: a.whole_word,
    };
    let out = app
        .services
        .get_decision(input, CancellationToken::new())
        .await;
    app.shutdown().await;
    match out {
        Ok(o) => {
            if a.json {
                print_json(&o)
            } else {
                println!("{}", o.render());
                Ok(())
            }
        }
        Err(e) => {
            print_json(&e)?;
            bail!("акт не получен: {}", e.message)
        }
    }
}

/// Значение перечисления из строки так, как оно приходит в JSON.
fn wire_enum<T: serde::de::DeserializeOwned>(what: &str, v: &str) -> anyhow::Result<T> {
    serde_json::from_value(serde_json::Value::String(v.trim().to_string()))
        .with_context(|| format!("неизвестное значение {what}: {v}"))
}

async fn export(g: &crate::config::GlobalArgs, a: ExportArgs) -> anyhow::Result<()> {
    if a.job.is_some() {
        require_service_store(g, "export --job")?;
    }
    let section = match &a.section {
        Some(s) => Some(s.parse::<Section>().map_err(anyhow::Error::msg)?),
        None => None,
    };
    let input = ExportInput {
        items: (!a.items.is_empty()).then(|| a.items.clone()),
        section,
        job_id: a.job.clone(),
        text: a
            .text
            .as_deref()
            .map(|t| wire_enum("--text", t))
            .transpose()?,
        format: a
            .format
            .as_deref()
            .map(|f| wire_enum("--format", f))
            .transpose()?,
        name: a.name.clone(),
    };
    let dir = crate::export::files::absolute(&a.out)
        .with_context(|| format!("каталог {}", a.out.display()))?;
    let app = App::build_with_export(
        g,
        Profile::None,
        tool_names(&all_groups()),
        ExportConfig::Files { dir },
    )
    .await?;
    let out = app.services.export(input, CancellationToken::new()).await;
    app.shutdown().await;
    match out {
        Ok(o) => {
            if a.json {
                print_json(&o)
            } else {
                println!("{}", o.render());
                Ok(())
            }
        }
        Err(e) => {
            print_json(&e)?;
            bail!("выгрузка не выполнена: {}", e.message)
        }
    }
}

/// Клиент sudact без хранилища — для служебных команд.
fn bare_client(g: &crate::config::GlobalArgs) -> anyhow::Result<SudactClient> {
    SudactClient::new(
        crate::app::upstream_config(g),
        crate::upstream::Interpreters {
            ajax: parse::interpret_ajax,
            sync: parse::interpret_sync,
        },
    )
}

async fn build_dicts(g: &crate::config::GlobalArgs, a: BuildDictsArgs) -> anyhow::Result<()> {
    let client = bare_client(g)?;
    let ct = CancellationToken::new();
    let mut sections = BTreeMap::new();
    for s in [
        Section::Regular,
        Section::Magistrate,
        Section::Arbitral,
        Section::Vsrf,
    ] {
        let html = client
            .fetch_html(&PageTarget::Landing(s), Priority::Interactive, &ct)
            .await
            .with_context(|| format!("страница раздела {s} не получена"))?;
        let d = parse::forms::parse_form_dicts(s, &html)
            .map_err(|e| anyhow::anyhow!("форма раздела {s} не разобрана: {}", e.detail))?;
        eprintln!(
            "{s}: регионов/округов {}, инстанций {}",
            d.area.len(),
            d.instance.len()
        );
        sections.insert(s, d);
    }
    let dicts = Dicts {
        built_at: Utc::now().format("%Y-%m-%d").to_string(),
        source: "sudact.ru: формы разделов (команда build-dicts)".into(),
        sections,
    };
    write_file(&a.out, &serde_json::to_string_pretty(&dicts)?)?;
    eprintln!("справочники записаны в {}", a.out.display());
    Ok(())
}

fn write_file(path: &Path, content: &str) -> anyhow::Result<()> {
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, content).with_context(|| format!("не записан {}", path.display()))
}

/// Известные открытые страницы для эталонов и канарейки (адреса, не закрытые в robots.txt).
const KNOWN_DOC: (&str, Section) = ("T13cdsfA411P", Section::Regular);
const KNOWN_JUDGE: &str = "JrU1fRRNMwrt";
const KNOWN_COURT: &str = "I2RANpIcphUR";

async fn capture(g: &crate::config::GlobalArgs, a: CaptureArgs) -> anyhow::Result<()> {
    // Снимаются только открытые адреса: страницы разделов, акта, судьи, суда и
    // автодополнение. Адрес поиска doc_ajax закрыт в robots.txt и сюда не входит.
    let client = bare_client(g)?;
    let ct = CancellationToken::new();
    std::fs::create_dir_all(&a.out)?;
    let mut done: Vec<String> = Vec::new();
    for s in [
        Section::Regular,
        Section::Magistrate,
        Section::Arbitral,
        Section::Vsrf,
    ] {
        let html = client
            .fetch_html(&PageTarget::Landing(s), Priority::Interactive, &ct)
            .await?;
        let f = format!("{s}_landing.html");
        write_file(&a.out.join(&f), &html)?;
        done.push(f);
    }
    let doc = DocRef::new(KNOWN_DOC.1, DocId::parse(KNOWN_DOC.0).context("doc_id")?);
    let html = client
        .fetch_html(&PageTarget::Doc(doc), Priority::Interactive, &ct)
        .await?;
    let f = format!("regular_doc_{}.html", KNOWN_DOC.0);
    write_file(&a.out.join(&f), &html)?;
    done.push(f);
    let judge = EntityRef {
        section: Section::Regular,
        kind: EntityKind::Judge,
        id: EntityId::parse(KNOWN_JUDGE).context("judge id")?,
    };
    let html = client
        .fetch_html(
            &PageTarget::Judge { judge, page: 1 },
            Priority::Interactive,
            &ct,
        )
        .await?;
    let f = format!("regular_judge_{KNOWN_JUDGE}.html");
    write_file(&a.out.join(&f), &html)?;
    done.push(f);
    let court = EntityRef {
        section: Section::Regular,
        kind: EntityKind::Court,
        id: EntityId::parse(KNOWN_COURT).context("court id")?,
    };
    let html = client
        .fetch_html(&PageTarget::Court(court), Priority::Interactive, &ct)
        .await?;
    let f = format!("regular_court_{KNOWN_COURT}.html");
    write_file(&a.out.join(&f), &html)?;
    done.push(f);
    let body = client
        .autocomplete(
            Section::Regular,
            AutocompleteKind::Article,
            "333 ГК",
            &[],
            Priority::Interactive,
            &ct,
        )
        .await?;
    let f = "autocomplete_regular_lawchunkinfo_333_gk.json".to_string();
    write_file(&a.out.join(&f), &body)?;
    done.push(f);
    let readme = format!(
        "# Эталонные страницы sudact.ru, {}\n\nСняты командой `capture-fixtures`. Только открытые адреса (не закрытые в robots.txt).\n\n{}\n",
        Utc::now().format("%Y-%m-%d"),
        done.iter()
            .map(|f| format!("- `{f}`"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    write_file(&a.out.join("README.md"), &readme)?;
    eprintln!("снято {} файлов в {}", done.len(), a.out.display());
    Ok(())
}

/// Команде нужна база службы: без `--data-dir` хранилище пустое и живёт в
/// памяти, и ответ был бы ложным («заданий нет», «не найдено»). Каталог без
/// базы — скорее всего опечатка в пути: `Store::open` создал бы там новую,
/// пустую базу.
fn require_service_store(g: &crate::config::GlobalArgs, what: &str) -> anyhow::Result<()> {
    let Some(dir) = &g.data_dir else {
        bail!(
            "{what}: нужен каталог данных службы — --data-dir /var/lib/sudact-mcp-rs \
             (или SUDACT_DATA_DIR); без него хранилище пустое, в памяти, и ответ был бы ложным"
        );
    };
    let db = dir.join(crate::app::DB_FILE);
    if !db.is_file() {
        bail!(
            "{what}: в {} нет базы {}; проверьте путь --data-dir",
            dir.display(),
            crate::app::DB_FILE
        );
    }
    Ok(())
}

async fn doctor(g: &crate::config::GlobalArgs, a: DoctorArgs) -> anyhow::Result<()> {
    if a.record && g.data_dir.is_none() {
        bail!(
            "doctor --record: нужен --data-dir (каталог данных службы), иначе результат \
             канарейки запишется в хранилище в памяти и пропадёт; для проверки без записи — doctor без --record"
        );
    }
    let app = App::build(g, Profile::None, tool_names(&all_groups())).await?;
    let ct = CancellationToken::new();

    // 1. Известный поиск через основной путь (doc_ajax), как диалоговый вызов.
    let query = SiteQuery {
        text: Some("снижение неустойки".into()),
        area: Some("1011".into()),
        date_from: chrono::NaiveDate::from_ymd_opt(2025, 10, 1),
        date_to: chrono::NaiveDate::from_ymd_opt(2025, 12, 31),
        ..SiteQuery::default()
    };
    let req = SearchRequest::new(Section::Regular, query, 1);
    let search = match app
        .client
        .search_page(&req, Priority::Interactive, &ct)
        .await
    {
        Ok(p) if !p.cards.is_empty() && !p.relaxed_fallback => format!(
            "ok: {} карточек, найдено {}",
            p.cards.len(),
            match p.total {
                Some(t) if t.lower_bound => format!("более {}", t.count),
                Some(t) => t.count.to_string(),
                None => "—".to_string(),
            }
        ),
        Ok(p) => format!(
            "fail: известный поиск вернул пустую выдачу (relaxed_fallback = {})",
            p.relaxed_fallback
        ),
        Err(e) => format!("fail: {e}"),
    };

    // 2. Известный акт — мимо кэша, прямо с сайта.
    let doc = DocRef::new(KNOWN_DOC.1, DocId::parse(KNOWN_DOC.0).context("doc_id")?);
    let decision = match app
        .client
        .fetch_html(&PageTarget::Doc(doc.clone()), Priority::Interactive, &ct)
        .await
    {
        Ok(html) => match parse::parse_decision(doc.section, &doc.doc_id, &html) {
            Ok(d) if !d.text.is_empty() => format!(
                "ok: {} символов, дата в шапке {}",
                d.char_count(),
                d.header
                    .date_resolutive
                    .as_ref()
                    .map(|q| q.value.format("%Y-%m-%d").to_string())
                    .unwrap_or_else(|| "не извлечена".to_string())
            ),
            Ok(_) => "fail: пустой текст".to_string(),
            Err(e) => format!("fail: разбор: {}", e.detail),
        },
        Err(e) => format!("fail: {e}"),
    };

    let ok = search.starts_with("ok") && decision.starts_with("ok");
    let rec = CanaryRecord {
        at: Utc::now().to_rfc3339(),
        ok,
        search,
        decision,
        parser_version: PARSER_VERSION,
    };
    println!("поиск: {}\nакт:   {}", rec.search, rec.decision);
    if a.record {
        app.store
            .set_meta("canary", &serde_json::to_string(&rec)?)
            .await?;
    }
    app.shutdown().await;
    if ok {
        println!("итог: разбор и доступ в порядке");
        Ok(())
    } else {
        bail!("итог: канарейка не прошла")
    }
}

async fn jobs(g: &crate::config::GlobalArgs, a: JobsArgs) -> anyhow::Result<()> {
    require_service_store(g, "jobs")?;
    let app = App::build(g, Profile::None, tool_names(&all_groups())).await?;
    let r = match a.action {
        JobsAction::List => app
            .sampler
            .list()
            .await
            .map(|v| serde_json::to_value(v).unwrap_or_default()),
        JobsAction::Cancel { job_id } => app
            .sampler
            .cancel(&job_id)
            .await
            .map(|v| serde_json::to_value(v).unwrap_or_default()),
        JobsAction::Delete { job_id, export_dir } => match app.sampler.delete(&job_id).await {
            Ok(()) => {
                // Выгрузки задания по ссылке несут его параметры: прочь вместе
                // с ним, не дожидаясь обслуживания службы.
                let removed = match link_root(export_dir.as_deref(), g.data_dir.as_deref()) {
                    Ok(root) => drop_deleted_job_exports(root, &app.store).await,
                    Err(e) => Err(e),
                };
                let removed = removed
                    .inspect_err(|e| {
                        eprintln!(
                            "задание удалено, его выгрузки по ссылке — нет: {e:#}; служба удалит их при обслуживании (до 10 минут)"
                        )
                    })
                    .ok();
                Ok(serde_json::json!({ "deleted": job_id, "exports_removed": removed }))
            }
            Err(e) => Err(e),
        },
    };
    match r {
        Ok(v) => print_json(&v),
        Err(e) => {
            print_json(&e)?;
            bail!("{}", e.message)
        }
    }
}

/// Удаляет из каталога выгрузок службы `root` выгрузки заданий этой базы,
/// которых в ней больше нет. Возвращает число удалённых.
async fn drop_deleted_job_exports(
    root: std::path::PathBuf,
    store: &crate::store::Store,
) -> anyhow::Result<u32> {
    let live = crate::sampling::live_export_jobs(store, Utc::now()).await?;
    let links = LinkStore::new(root, None, crate::export::DEFAULT_TTL, DEFAULT_CAP_BYTES);
    let n = tokio::task::spawn_blocking(move || links.drop_orphans(&live))
        .await
        .context("удаление выгрузок прервалось")?
        .context("выгрузки задания не удалены")?;
    Ok(n)
}

fn hash_token(a: HashTokenArgs) -> anyhow::Result<()> {
    let token = match a.token {
        Some(t) => t,
        None => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            s
        }
    };
    let token = token.trim();
    if token.len() < 16 {
        bail!("токен слишком короткий: нужно не меньше 16 символов (openssl rand -hex 32)");
    }
    println!("{}", http::hash_token(token));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// Команда с явно заданным (или явно отсутствующим) каталогом данных:
    /// переменная окружения SUDACT_DATA_DIR на тест не влияет.
    fn parse(args: &[&str], data_dir: Option<&Path>) -> Cli {
        let mut cli = Cli::try_parse_from(args).expect("аргументы");
        cli.global.data_dir = data_dir.map(Path::to_path_buf);
        cli
    }

    fn err_of(r: anyhow::Result<()>) -> String {
        format!("{:#}", r.expect_err("команда должна отказать"))
    }

    /// Без каталога данных `jobs` отказывает, а не отвечает по пустой базе в
    /// памяти («заданий нет», «задание не найдено»).
    #[tokio::test]
    async fn jobs_refuse_without_service_store() {
        for args in [
            &["sudact-mcp-rs", "jobs", "list"][..],
            &["sudact-mcp-rs", "jobs", "cancel", "abc123"],
            &["sudact-mcp-rs", "jobs", "delete", "abc123"],
        ] {
            let e = err_of(run(parse(args, None)).await);
            assert!(e.contains("--data-dir"), "{e}");
        }
        // Каталог без базы — опечатка в пути, а не пустой список.
        let dir = tempfile::tempdir().expect("каталог");
        let e = err_of(run(parse(&["sudact-mcp-rs", "jobs", "list"], Some(dir.path()))).await);
        assert!(e.contains(crate::app::DB_FILE), "{e}");
        assert!(
            !dir.path().join(crate::app::DB_FILE).exists(),
            "база не создана"
        );
    }

    #[tokio::test]
    async fn jobs_list_reads_the_service_store() {
        let dir = tempfile::tempdir().expect("каталог");
        // База службы: создаётся при первом открытии.
        let g = parse(&["sudact-mcp-rs", "jobs", "list"], Some(dir.path())).global;
        drop(crate::app::open_store(&g).expect("хранилище"));
        run(parse(&["sudact-mcp-rs", "jobs", "list"], Some(dir.path())))
            .await
            .expect("список заданий");
    }

    /// `export` проверяет вход до обращения к сайту; выгрузка задания требует
    /// базы службы, как `jobs`.
    #[tokio::test]
    async fn export_checks_input_before_any_request() {
        let dir = tempfile::tempdir().expect("каталог");
        let out = dir.path().join("out");
        let out = out.to_str().expect("путь");
        let e = err_of(run(parse(&["sudact-mcp-rs", "export", "--out", out], None)).await);
        assert!(e.contains("выгрузка не выполнена"), "{e}");
        let e = err_of(
            run(parse(
                &["sudact-mcp-rs", "export", "--job", "abc", "--out", out],
                None,
            ))
            .await,
        );
        assert!(e.contains("--data-dir"), "{e}");
        for (flag, value) in [("--text", "all"), ("--format", "pdf")] {
            let e = err_of(
                run(parse(
                    &[
                        "sudact-mcp-rs",
                        "export",
                        flag,
                        value,
                        "--out",
                        out,
                        "AbCdEf12",
                    ],
                    None,
                ))
                .await,
            );
            assert!(e.contains(flag), "{e}");
        }
        let e = err_of(
            run(parse(
                &[
                    "sudact-mcp-rs",
                    "export",
                    "--section",
                    "moon",
                    "--out",
                    out,
                    "AbCdEf12",
                ],
                None,
            ))
            .await,
        );
        assert!(e.contains("moon"), "{e}");
        assert!(!dir.path().join("out").exists(), "папка не создана");
    }

    /// Доставка выгрузки по транспорту: stdio — абсолютная папка, HTTP —
    /// ссылки с адресом из --public-url или первого --public-host.
    #[test]
    fn export_config_by_transport() {
        let serve = |args: &[&str]| match Cli::try_parse_from(args).expect("аргументы") {
            Cli {
                command: Command::Serve(s),
                mut global,
            } => {
                global.data_dir = None;
                (global, s)
            }
            other => panic!("{other:?}"),
        };
        let (g, mut s) = serve(&["sudact-mcp-rs", "serve"]);
        s.export_dir = Some("rel/out".into());
        match export_config(&g, &s).expect("настройка") {
            ExportConfig::Files { dir } => {
                assert!(dir.is_absolute());
                assert!(dir.ends_with("rel/out"));
            }
            other => panic!("{other:?}"),
        }
        let (g, mut s) = serve(&[
            "sudact-mcp-rs",
            "serve",
            "--transport",
            "http",
            "--public-host",
            "MCP.example.org",
        ]);
        s.public_url = None;
        s.export_dir = None;
        match export_config(&g, &s).expect("настройка") {
            ExportConfig::Link(l) => {
                assert_eq!(l.public_base(), Some("https://mcp.example.org"));
                assert_eq!(l.ttl(), Duration::from_secs(s.export_ttl_hours * 3600));
                // Без каталога данных — постоянный каталог во временном
                // каталоге системы, а не новый случайный на каждый процесс.
                assert_eq!(l.root(), crate::export::links::temp_root());
                assert!(l.root().starts_with(std::env::temp_dir()));
            }
            other => panic!("{other:?}"),
        }
        // С каталогом данных — <data-dir>/exports; --export-dir сильнее.
        let mut gd = g.clone();
        gd.data_dir = Some("/var/lib/sudact".into());
        match export_config(&gd, &s).expect("настройка") {
            ExportConfig::Link(l) => {
                assert_eq!(l.root(), Path::new("/var/lib/sudact/exports"));
            }
            other => panic!("{other:?}"),
        }
        s.export_dir = Some("rel/x".into());
        match export_config(&gd, &s).expect("настройка") {
            ExportConfig::Link(l) => {
                assert!(l.root().is_absolute());
                assert!(l.root().ends_with("rel/x"));
            }
            other => panic!("{other:?}"),
        }
        s.export_dir = None;
        s.public_url = Some("https://files.example.org/base/".into());
        match export_config(&g, &s).expect("настройка") {
            ExportConfig::Link(l) => {
                assert_eq!(l.public_base(), Some("https://files.example.org/base"));
            }
            other => panic!("{other:?}"),
        }
        s.public_url = Some("files.example.org".into());
        assert!(export_config(&g, &s).is_err());
        s.public_url = None;
        s.public_hosts.clear();
        match export_config(&g, &s).expect("настройка") {
            ExportConfig::Link(l) => assert_eq!(l.public_base(), None),
            other => panic!("{other:?}"),
        }
    }

    /// `doctor --record` без каталога данных отказывает до обращения к сайту:
    /// запись канарейки в память пропала бы молча.
    #[tokio::test]
    async fn doctor_record_refuses_without_data_dir() {
        let e = err_of(run(parse(&["sudact-mcp-rs", "doctor", "--record"], None)).await);
        assert!(e.contains("--data-dir"), "{e}");
    }
}
