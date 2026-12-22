//! `sudact_export`: акты файлами — папкой на диске (stdio) или ссылками
//! (HTTP), чтобы полные тексты не шли в контекст модели.
//!
//! - Ровно одно из `items` (1–30 ссылок или `doc_id`) и `job_id` (строки
//!   задания выборки, не больше 200; больше — `truncated` и примечание).
//! - Акты берутся тем же путём, что у `sudact_get_decision`: сначала кэш, затем
//!   сайт (диалоговая полоса). Голый `doc_id` без `section` ищется по разделам.
//! - Срок диалога: новые запросы начинаются до 3/4 срока (45 с из 60),
//!   начатый ждётся до срока `Clock::stop` (50 с). Что не успело, — в `failed` с
//!   `upstream_timeout` и советом повторить вызов: полученные акты уже в
//!   кэше (при выключенном кэше — выгрузить остальное списком `items`). Ни
//!   один акт не пропадает молча: каждый либо в `files`, либо в `failed`.
//! - В ответе неудавшийся элемент возвращается как его передали; в файлы
//!   набора (`README.md`) он идёт только проверенной ссылкой, `doc_id` или
//!   номером в списке: текст пользователя (запрос в ссылке, свободный текст)
//!   на диск не пишется (architecture.md, 7).
//! - Выгрузка задания по ссылке живёт не дольше задания (`JobBound`).
//! - Набор строится и записывается вне потока исполнителя (`spawn_blocking`).
//!
//! В журнал идёт только исход и время вызова; ни ссылок, ни номера задания,
//! ни имени набора.

use std::sync::Arc;

use chrono::Utc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::Inner;
use super::common::{Clock, brief, call_timeout, with_cancel};
use super::decision::{case_number_instead, locator_refs, read};
use crate::api::{
    EXPORT_MAX_ITEMS, EXPORT_MAX_JOB_ROWS, ExportDelivery, ExportFailure, ExportFile, ExportInput,
    ExportOutput, ExportText, JobRows,
};
use crate::domain::ids::{DocLocator, parse_doc_locator};
use crate::domain::{Decision, DocRef, ErrorCode, Section, ToolError};
use crate::export::bundle::{self, ZIP_FILE};
use crate::export::{ActEntry, BundleSpec, ExportConfig, JobBound, JobMeta, files};

/// Совет при некорректном элементе `items`.
const BAD_ITEM_ACTION: &str = "Передайте ссылку на акт sudact.ru (https://sudact.ru/раздел/doc/ID/ или https://sudact.ru/law/путь/) или doc_id из выдачи.";

/// Акт, который нужно выгрузить.
#[derive(Debug, Clone)]
struct Target {
    /// Как акт задан: элемент `items` или ссылка строки задания.
    item: String,
    /// Как акт назван в файлах набора: каноническая ссылка или `doc_id`.
    label: String,
    /// Где искать: один раздел или перебор разделов.
    refs: Vec<DocRef>,
    part: Option<String>,
    weight: Option<f64>,
}

/// Невыгруженный акт: `out` — для ответа (элемент как его передали),
/// `disk` — для `README.md` набора (без текста пользователя).
struct Failed {
    out: ExportFailure,
    disk: ExportFailure,
}

impl Failed {
    fn of(t: &Target, error: ToolError) -> Failed {
        Failed {
            disk: ExportFailure {
                item: t.label.clone(),
                error: error.clone(),
            },
            out: ExportFailure {
                item: t.item.clone(),
                error,
            },
        }
    }
}

/// Что выгружать.
struct Plan {
    targets: Vec<Target>,
    failed: Vec<Failed>,
    job: Option<JobMeta>,
    /// Выгрузка задания: его метка и момент удаления.
    bound: Option<JobBound>,
    notes: Vec<String>,
    truncated: bool,
}

/// Что записано и где.
struct Delivered {
    delivery: ExportDelivery,
    bundle: String,
    dir: Option<String>,
    zip_url: Option<String>,
    index_url: Option<String>,
    expires_at: Option<String>,
    files: Vec<ExportFile>,
}

pub(super) async fn run(
    inner: &Arc<Inner>,
    input: ExportInput,
    cancel: CancellationToken,
) -> Result<ExportOutput, ToolError> {
    let clock = Clock::start(inner.cfg.deadline);
    let work = tokio::time::timeout_at(clock.hard, export(inner.clone(), input, clock));
    with_cancel(&cancel, async move {
        work.await
            .map_err(|_| call_timeout("Выгрузка актов", &clock))?
    })
    .await
}

fn no_public_url() -> ToolError {
    ToolError::internal(
        "Выгрузка по ссылке не настроена: у сервера не задан публичный адрес \
         (--public-url или --public-host), ссылку на файлы построить не из чего.",
    )
    .with_action(
        "Сообщите владельцу сервера. Пока читайте акты через sudact_get_decision или ресурс sudact://act/раздел/doc_id.",
    )
}

async fn export(
    inner: Arc<Inner>,
    input: ExportInput,
    clock: Clock,
) -> Result<ExportOutput, ToolError> {
    let started = Instant::now();
    if let ExportConfig::Link(store) = &inner.cfg.export
        && store.public_base().is_none()
    {
        return Err(no_public_url());
    }
    let text = input.text.unwrap_or_default();
    let format = input.format.unwrap_or_default();
    let mut plan = plan(&inner, &input).await?;
    let (name, name_note) = bundle_name(input.name.as_deref())?;
    plan.notes.extend(name_note);
    if let (ExportConfig::Link(store), Some(b)) = (&inner.cfg.export, &plan.bound) {
        // Ссылка на выгрузку задания не переживёт задание.
        let now = Utc::now();
        let until = store.expires_at(now, Some(b));
        if until <= now {
            return Err(job_expired(&plan));
        }
        if until < store.expires_at(now, None) {
            plan.notes.push(format!(
                "Выгрузка задания живёт не дольше задания: ссылки действуют до {}, когда задание удалится.",
                until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ));
        }
    }

    // Новые запросы — до 3/4 срока; начатый ждётся до `stop`.
    let cache_on = inner.store.config().doc_cache_enabled;
    let stop_new = started + clock.deadline * 3 / 4;
    let total = plan.targets.len() + plan.failed.len();
    let mut acts: Vec<ActEntry> = Vec::with_capacity(plan.targets.len());
    let mut failed = plan.failed;
    // Кэш — до первого обращения к сайту: зависшая ссылка в начале списка не
    // должна отнять время у актов, которые уже есть.
    let mut ready = Vec::with_capacity(plan.targets.len());
    for t in &plan.targets {
        ready.push(from_cache(&inner, &t.refs).await);
    }
    for (t, ready) in plan.targets.into_iter().zip(ready) {
        if let Some(decision) = ready {
            acts.push(ActEntry {
                decision,
                part: t.part,
                weight: t.weight,
            });
            continue;
        }
        if Instant::now() >= stop_new {
            failed.push(Failed::of(&t, late(&clock, false, cache_on)));
            continue;
        }
        match tokio::time::timeout_at(clock.stop, read(&inner, &t.refs)).await {
            Ok(Ok((d, _))) => acts.push(ActEntry {
                decision: d,
                part: t.part,
                weight: t.weight,
            }),
            Ok(Err(e)) => failed.push(Failed::of(&t, e)),
            Err(_) => failed.push(Failed::of(&t, late(&clock, true, cache_on))),
        }
    }
    let (failed, failed_disk): (Vec<ExportFailure>, Vec<ExportFailure>) =
        failed.into_iter().map(|f| (f.out, f.disk)).unzip();
    if acts.is_empty() {
        return Err(nothing_exported(&failed, total));
    }
    if text == ExportText::Operative && acts.iter().any(|a| a.decision.section == Section::Law) {
        plan.notes.push(
            "text=operative к актам законодательства не применяется: у них нет шапки и резолютивной части, выгружен весь текст."
                .to_string(),
        );
    }

    let delivered = deliver(
        &inner.cfg.export,
        name,
        text,
        format,
        plan.job,
        plan.bound,
        acts,
        &failed_disk,
    )
    .await?;
    let mut notes = plan.notes;
    if !failed.is_empty() {
        notes.push(format!(
            "Выгружено {} из {total}; остальные — в «Не выгружены» и в README.md набора.",
            delivered.files.len()
        ));
    }
    Ok(ExportOutput {
        delivery: delivered.delivery,
        bundle: delivered.bundle,
        dir: delivered.dir,
        zip_url: delivered.zip_url,
        index_url: delivered.index_url,
        expires_at: delivered.expires_at,
        files: delivered.files,
        failed,
        notes,
        truncated: plan.truncated,
    })
}

/// Акт из кэша, если он там есть; сайт не спрашивается.
async fn from_cache(inner: &Inner, refs: &[DocRef]) -> Option<Decision> {
    let source = inner.source.as_ref()?;
    for r in refs {
        if let Some(d) = source.decision_cached(r).await {
            return Some(d);
        }
    }
    None
}

/// Акт не получен к сроку вызова: `started` — запрос был начат; `cache_on` —
/// кэш актов сервера включён (повтор возьмёт полученное из кэша).
fn late(clock: &Clock, started: bool, cache_on: bool) -> ToolError {
    let what = if started {
        "Акт не получен"
    } else {
        "Акт не запрашивался"
    };
    ToolError::new(
        ErrorCode::UpstreamTimeout,
        format!(
            "{what}: время вызова ({} с) на исходе; это не значит, что акта нет.",
            clock.secs()
        ),
    )
    .with_action(if cache_on {
        "Повторите вызов — полученные акты уже в кэше."
    } else {
        "Кэш актов на сервере выключен (--no-doc-cache): повтор того же вызова прочтёт всё заново. \
         Выгрузите не полученные акты отдельным вызовом — списком items, до 30 за вызов."
    })
}

/// Задание удалится раньше, чем выгрузку успеют скачать.
fn job_expired(plan: &Plan) -> ToolError {
    let id = plan.job.as_ref().map_or("", |j| j.job_id.as_str());
    ToolError::new(
        ErrorCode::JobNotFound,
        format!("Срок задания {id} истёк: оно удаляется вместе с параметрами, выгружать нечего."),
    )
    .with_action("Соберите выборку заново: sudact_sample_start с fresh: true.")
}

/// Ни один акт не выгружен: ошибка вызова с кодом первой неудачи и сводкой.
fn nothing_exported(failed: &[ExportFailure], total: usize) -> ToolError {
    let Some(first) = failed.first() else {
        return ToolError::invalid("Выгружать нечего.");
    };
    let mut lines: Vec<String> = failed
        .iter()
        .take(5)
        .map(|f| {
            format!(
                "{} — {}",
                crate::parse::text::ellipsize(&f.item, 80),
                brief(&f.error)
            )
        })
        .collect();
    if failed.len() > 5 {
        lines.push(format!("и ещё {}", failed.len() - 5));
    }
    ToolError {
        message: format!(
            "Ни один акт не выгружен ({} из {total}): {}.",
            failed.len(),
            lines.join("; ")
        ),
        suggestions: Vec::new(),
        ..first.error.clone()
    }
}

/// Имя набора: очищенное имя пользователя или имя по умолчанию; второе
/// значение — примечание, если имя изменено.
fn bundle_name(raw: Option<&str>) -> Result<(String, Option<String>), ToolError> {
    let fallback = || {
        crate::export::default_name(Utc::now()).map_err(|e| {
            ToolError::internal(format!("Имя набора не создано: {e}."))
                .with_action("Передайте name явно.")
        })
    };
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((fallback()?, None));
    };
    match crate::export::sanitize_name(raw) {
        Some(n) if n == raw => Ok((n, None)),
        Some(n) => Ok((
            n.clone(),
            Some(format!(
                "name приведено к допустимому виду [a-z0-9._-]: {n}."
            )),
        )),
        None => {
            let n = fallback()?;
            Ok((
                n.clone(),
                Some(format!(
                    "name не содержит допустимых знаков [a-z0-9._-]: взято имя {n}."
                )),
            ))
        }
    }
}

/// Проверяет вход и составляет перечень актов.
async fn plan(inner: &Inner, input: &ExportInput) -> Result<Plan, ToolError> {
    let job_id = input
        .job_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (&input.items, job_id) {
        (Some(_), Some(_)) => Err(ToolError::invalid(
            "Заданы и items, и job_id: нужно ровно одно из них.",
        )
        .with_action("Передайте либо items (ссылки или doc_id), либо job_id задания выборки.")),
        (None, None) => Err(ToolError::invalid(
            "Не задано, что выгружать: нужно ровно одно из items и job_id.",
        )
        .with_action(
            "Передайте items — ссылки на акты или doc_id из выдачи — или job_id задания выборки.",
        )),
        (Some(items), None) => item_plan(items, input.section),
        (None, Some(job_id)) => {
            let mut p = job_plan(inner, job_id).await?;
            if input.section.is_some() {
                p.notes.push(
                    "section с job_id не нужен: раздел каждого акта — из строк задания."
                        .to_string(),
                );
            }
            Ok(p)
        }
    }
}

fn item_plan(items: &[String], section: Option<Section>) -> Result<Plan, ToolError> {
    if items.is_empty() {
        return Err(ToolError::invalid("items: пустой список.")
            .with_action("Передайте от 1 до 30 ссылок на акты или doc_id из выдачи."));
    }
    if items.len() > EXPORT_MAX_ITEMS {
        return Err(ToolError::invalid(format!(
            "items: не больше {EXPORT_MAX_ITEMS} актов за вызов, передано {}.",
            items.len()
        ))
        .with_action(
            "Разделите список на несколько вызовов (с разными name) или соберите выборку и выгрузите её по job_id.",
        ));
    }
    let mut notes = Vec::new();
    let mut targets: Vec<Target> = Vec::new();
    let mut failed: Vec<Failed> = Vec::new();
    let mut repeated: Vec<String> = Vec::new();
    for (n, raw) in items.iter().enumerate() {
        let item = raw.trim().to_string();
        // В файлы набора — только проверенное: ссылка без запроса и якоря или doc_id.
        let (refs, label) = match parse_doc_locator(&item) {
            Ok(locator) => {
                let label = match &locator {
                    DocLocator::Ref(r) => r.url(),
                    DocLocator::BareId(id) => id.to_string(),
                };
                let mut mismatch = Vec::new();
                let refs = locator_refs(locator, section, &mut mismatch);
                notes.extend(mismatch.into_iter().map(|n| format!("{item}: {n}")));
                match refs {
                    Ok(refs) => (refs, label),
                    // Голый doc_id проверен по форме: в README он пишется как есть.
                    Err(error) => {
                        failed.push(Failed {
                            out: ExportFailure {
                                item,
                                error: error.clone(),
                            },
                            disk: ExportFailure { item: label, error },
                        });
                        continue;
                    }
                }
            }
            Err(e) => {
                failed.push(Failed {
                    out: ExportFailure {
                        item,
                        error: case_number_instead(raw).unwrap_or_else(|| {
                            ToolError::invalid(format!("{e}.")).with_action(BAD_ITEM_ACTION)
                        }),
                    },
                    // Ни элемента, ни сообщения разбора (в нём бывает кусок
                    // элемента): только номер в списке.
                    disk: ExportFailure {
                        item: format!("элемент №{} списка items", n + 1),
                        error: ToolError::invalid("не ссылка на акт sudact и не doc_id.")
                            .with_action(BAD_ITEM_ACTION),
                    },
                });
                continue;
            }
        };
        if targets.iter().any(|t| t.refs == refs) {
            repeated.push(item);
            continue;
        }
        targets.push(Target {
            item,
            label,
            refs,
            part: None,
            weight: None,
        });
    }
    if !repeated.is_empty() {
        notes.push(format!(
            "Повторы выгружены один раз: {}.",
            repeated.join(", ")
        ));
    }
    if targets.is_empty() {
        let first = failed
            .first()
            .map(|f| f.out.error.message.clone())
            .unwrap_or_default();
        return Err(ToolError::invalid(format!(
            "items: ни одной ссылки на акт или doc_id ({first})"
        ))
        .with_action(
            "Передайте ссылки на акты sudact.ru (https://sudact.ru/раздел/doc/ID/ или https://sudact.ru/law/путь/) или doc_id из выдачи.",
        ));
    }
    Ok(Plan {
        targets,
        failed,
        job: None,
        bound: None,
        notes,
        truncated: false,
    })
}

async fn job_plan(inner: &Inner, job_id: &str) -> Result<Plan, ToolError> {
    let Some(rows_of) = &inner.job_rows else {
        return Err(ToolError::new(
            ErrorCode::JobNotFound,
            format!("Задание {job_id} не найдено: выборки на этом сервере недоступны."),
        )
        .with_action("Передайте акты списком в items."));
    };
    let JobRows {
        job_id,
        state,
        total_rows,
        rows,
        report,
        bound,
    } = rows_of(job_id.to_string(), EXPORT_MAX_JOB_ROWS).await?;
    if rows.is_empty() {
        return Err(ToolError::invalid(if state.is_finished() {
            format!("В задании {job_id} нет строк: выгружать нечего.")
        } else {
            format!("Задание {job_id} ещё не отобрало строк: выгружать пока нечего.")
        })
        .with_action("Проверьте состояние задания: sudact_sample_status."));
    }
    let mut notes = Vec::new();
    if !state.is_finished() {
        notes.push(format!(
            "Задание ещё выполняется ({}): выгружены строки, отобранные к этому моменту; веса могут измениться.",
            state.as_str()
        ));
    }
    let shown = u32::try_from(rows.len()).unwrap_or(u32::MAX);
    let truncated = total_rows > shown;
    if truncated {
        notes.push(format!(
            "В задании {total_rows} строк: выгружены первые {shown} (предел {EXPORT_MAX_JOB_ROWS} за вызов)."
        ));
    }
    let targets = rows
        .into_iter()
        .map(|r| {
            let at = DocRef::new(r.card.section, r.card.doc_id.clone());
            Target {
                item: r.card.url.clone(),
                label: at.url(),
                refs: vec![at],
                part: Some(r.part),
                weight: Some(r.weight),
            }
        })
        .collect();
    Ok(Plan {
        targets,
        failed: Vec::new(),
        job: Some(JobMeta {
            job_id,
            state,
            total_rows,
            report,
        }),
        bound: Some(bound),
        notes,
        truncated,
    })
}

/// Строит набор и доставляет его: папкой или ссылками. `failed` — неудачи в
/// виде для файлов набора; `bound` — срок и метка выгрузки задания (по
/// ссылке; папка stdio — файлы пользователя, сервер их не удаляет).
#[allow(clippy::too_many_arguments)]
async fn deliver(
    cfg: &ExportConfig,
    name: String,
    text: crate::api::ExportText,
    format: crate::api::ExportFormat,
    job: Option<JobMeta>,
    bound: Option<JobBound>,
    acts: Vec<ActEntry>,
    failed: &[ExportFailure],
) -> Result<Delivered, ToolError> {
    let cfg = cfg.clone();
    let failed = failed.to_vec();
    let now = Utc::now();
    let r = tokio::task::spawn_blocking(move || -> Result<Delivered, ToolError> {
        let spec = |name: &str| -> (crate::export::Bundle, Vec<ExportFile>) {
            bundle::build(
                &BundleSpec {
                    name,
                    created: now,
                    text,
                    format,
                    job: job.as_ref(),
                    failed: &failed,
                },
                &acts,
            )
        };
        match &cfg {
            ExportConfig::Files { dir } => {
                let io_err = |e: std::io::Error| {
                    ToolError::internal(format!(
                        "Выгрузка не записана в {}: {e}.",
                        dir.display()
                    ))
                    .with_action(
                        "Проверьте, что в каталог выгрузок можно писать (--export-dir, SUDACT_EXPORT_DIR), и повторите.",
                    )
                };
                let (path, name) = files::reserve(dir, &name).map_err(io_err)?;
                let (b, entries) = spec(&name);
                files::write_into(&path, &b).map_err(io_err)?;
                Ok(Delivered {
                    delivery: ExportDelivery::Files,
                    bundle: name,
                    dir: Some(path.display().to_string()),
                    zip_url: None,
                    index_url: None,
                    expires_at: None,
                    files: entries,
                })
            }
            ExportConfig::Link(store) => {
                let io_err = |e: std::io::Error| {
                    tracing::warn!(error = %e, "выгрузка не сохранена");
                    ToolError::internal("Выгрузка не сохранена на сервере.").with_action(
                        "Повторите позже; если ошибка повторяется, сообщите владельцу сервера.",
                    )
                };
                let (b, mut entries) = spec(&name);
                let zip = b.zip(now).map_err(io_err)?;
                let p = store
                    .publish_for(&b, &zip, now, bound.as_ref())
                    .map_err(io_err)?;
                for e in &mut entries {
                    e.download_url = store.url(&p.token, &e.file);
                }
                Ok(Delivered {
                    delivery: ExportDelivery::Link,
                    bundle: name,
                    dir: None,
                    zip_url: store.url(&p.token, ZIP_FILE),
                    index_url: store.url(&p.token, "index.md"),
                    expires_at: Some(
                        p.expires_at
                            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    ),
                    files: entries,
                })
            }
        }
    })
    .await;
    match r {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "выгрузка: задача записи завершилась сбоем");
            Err(
                ToolError::internal("Внутренняя ошибка при записи выгрузки.")
                    .with_action("Сообщите владельцу сервера; повтор вряд ли поможет."),
            )
        }
    }
}
