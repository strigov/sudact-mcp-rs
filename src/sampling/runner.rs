//! Исполнитель заданий: один фоновый обработчик, задания по очереди.
//!
//! Задание выполняется как повторяемая процедура: разведка → отбор →
//! тексты → отчёт. Полученные страницы и тексты записываются в хранилище
//! сразу, поэтому после перезапуска процедура повторяется с начала, но
//! запрашивает у сайта только то, чего ещё нет.

use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::Shared;
use super::collect::{Collection, collect};
use super::fetch::{Fetcher, Halt, JobSink, StoredPage};
use super::params::JobParams;
use super::recon::{self, Recon, Tree, reconnoitre};
use super::report;
use crate::api::{JobProgress, JobState, SamplePlan};
use crate::domain::error::NOT_ABSENCE;
use crate::domain::{DocId, DocRef, ErrorCode, ToolError};
use crate::parse::trim_operative;
use crate::store::jobs::{self, JobRecord, PartRecord, RowRecord};
use crate::store::{db_time, from_db_time};

/// Начало и хвост текста для `text_excerpt` (перенос `trim_operative`).
const EXCERPT_HEAD: usize = 1500;
const EXCERPT_TAIL: usize = 5000;

/// Пауза после ошибки хранилища, чтобы не крутиться впустую.
const BACKOFF: Duration = Duration::from_secs(5);

/// Фоновый обработчик: берёт задания по одному, пока процесс жив.
pub(crate) async fn worker(sh: Arc<Shared>) {
    loop {
        let next = sh.store.call(|c| jobs::next_runnable(c)).await;
        match next {
            Ok(Some(rec)) => {
                let failed = run_job(&sh, rec).await.err();
                sh.job_done.notify_waiters();
                if let Some(e) = failed {
                    tracing::warn!(error = %e, "задание сбора выборки прервано ошибкой хранилища");
                    tokio::time::sleep(BACKOFF).await;
                }
            }
            Ok(None) => sh.wake.notified().await,
            Err(e) => {
                tracing::warn!(error = %e, "очередь заданий недоступна");
                tokio::time::sleep(BACKOFF).await;
            }
        }
    }
}

/// Снимает отметку «выполняется» при выходе из задания.
struct ActiveGuard<'a> {
    sh: &'a Shared,
    job_id: String,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.sh.clear_active(&self.job_id);
    }
}

fn progress_of(rec: &JobRecord, budget: u32) -> JobProgress {
    let mut p: JobProgress = rec
        .progress_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    p.budget = budget;
    p
}

fn plan_of(rec: &JobRecord) -> Option<SamplePlan> {
    rec.plan_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
}

/// Выполняет (или продолжает) задание.
pub(crate) async fn run_job(sh: &Arc<Shared>, rec: JobRecord) -> anyhow::Result<()> {
    let started = std::time::Instant::now();
    let params: JobParams = match serde_json::from_str(&rec.params_json) {
        Ok(p) => p,
        Err(_) => {
            let err = ToolError::internal("Параметры задания повреждены: продолжить его нельзя.")
                .with_action("Запустите сбор заново: sudact_sample_start с fresh: true.");
            let progress = progress_of(&rec, 0);
            finish(sh, &rec, JobState::Failed, None, Some(&err), &progress).await?;
            return Ok(());
        }
    };
    let cancel = CancellationToken::new();
    sh.set_active(&rec.job_id, cancel.clone());
    let _guard = ActiveGuard {
        sh,
        job_id: rec.job_id.clone(),
    };
    let now = db_time(sh.now());
    let (id, run) = (rec.job_id.clone(), rec.run_id);
    if !sh
        .store
        .call(move |c| jobs::mark_running(c, &id, run, now))
        .await?
    {
        return Ok(());
    }
    let id = rec.job_id.clone();
    let pages = sh.store.call(move |c| jobs::load_pages(c, &id)).await?;
    let mut f = Fetcher::for_job(
        Arc::clone(&sh.upstream),
        params.section,
        sh.cfg.page_cost,
        params.budget,
        progress_of(&rec, params.budget),
        sh.cfg.rate_per_sec,
        JobSink {
            store: sh.store.clone(),
            job_id: rec.job_id.clone(),
            run_id: rec.run_id,
        },
        cancel,
    );
    for pr in &pages {
        if let Some(sp) = StoredPage::from_record(pr) {
            f.insert(&pr.part_key, pr.page, sp);
        }
    }
    let plan_used = plan_of(&rec).map_or(0, |p| p.requests_used_for_plan);

    // разведка (уточнение плана)
    let tree = reconnoitre(&params, &sh.dicts, &mut f).await;
    if stopped_silently(&f) {
        return Ok(());
    }
    let est = recon::estimate(&params, &tree, sh.cfg.per_page, sh.cfg.page_cost);
    let plan = recon::plan(
        &params,
        &tree,
        &est,
        (sh.daily_remaining)(),
        plan_used,
        sh.cfg.rate_per_sec,
    );
    f.estimate_total = est.requests.saturating_sub(plan_used);
    f.progress.parts_total = est.parts;
    let plan_json = serde_json::to_string(&plan)?;
    let progress_json = f.progress_json();
    let (id, run) = (rec.job_id.clone(), rec.run_id);
    let r = sh
        .store
        .call(move |c| jobs::save_plan(c, &id, run, &plan_json, &progress_json))
        .await;
    if !f.after_write(r) {
        return close(sh, &rec, &params, &tree, None, plan_used, &mut f).await;
    }

    // отбор
    let coll = collect(&params, &sh.cfg, &tree, &mut f).await;
    if stopped_silently(&f) {
        return Ok(());
    }
    save_selection(sh, &rec, &coll, &mut f).await;

    // тексты
    if params.with_texts && !stopped_silently(&f) {
        fetch_texts(sh, &rec, &params, &mut f).await?;
    }
    let r = close(sh, &rec, &params, &tree, Some(&coll), plan_used, &mut f).await;
    tracing::info!(
        section = params.section.as_str(),
        mode = ?params.resolved_mode(),
        parts = coll.parts.len(),
        rows = coll.rows.len(),
        requests_used = f.requests_used,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "задание сбора выборки завершено"
    );
    r
}

/// Задание удалено, пересоздано или отменено: ничего больше не пишем.
fn stopped_silently(f: &Fetcher) -> bool {
    matches!(f.halt, Some(Halt::Superseded | Halt::Cancelled))
}

/// Части и строки выборки в хранилище.
async fn save_selection(sh: &Shared, rec: &JobRecord, coll: &Collection, f: &mut Fetcher) {
    let parts: Vec<PartRecord> = coll
        .parts
        .iter()
        .enumerate()
        .map(|(i, pt)| PartRecord {
            part_key: pt.key.clone(),
            position: u32::try_from(i).unwrap_or(u32::MAX),
            part_json: serde_json::to_string(pt).unwrap_or_else(|_| "{}".into()),
        })
        .collect();
    let rows: Vec<RowRecord> = coll
        .rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let pt = &coll.parts[r.part];
            RowRecord {
                row_index: u32::try_from(i).unwrap_or(u32::MAX),
                part_key: pt.key.clone(),
                part_label: pt.label.clone(),
                doc_id: r.card.doc_id.as_str().to_string(),
                section: r.card.section.as_str().to_string(),
                card_json: serde_json::to_string(&r.card).unwrap_or_else(|_| "{}".into()),
                weight: r.weight,
                header_json: None,
                text_excerpt: None,
                text_error: None,
            }
        })
        .collect();
    f.progress.rows_selected = u32::try_from(rows.len()).unwrap_or(u32::MAX);
    let progress_json = f.progress_json();
    let (id, run) = (rec.job_id.clone(), rec.run_id);
    let r = sh
        .store
        .call(move |c| {
            Ok(jobs::save_parts(c, &id, run, &parts)?
                && jobs::save_rows(c, &id, run, &rows, &progress_json)?)
        })
        .await;
    f.after_write(r);
}

/// Тексты отобранных актов: шапка и резолютив. Сбой одного акта — `text_error`.
async fn fetch_texts(
    sh: &Shared,
    rec: &JobRecord,
    params: &JobParams,
    f: &mut Fetcher,
) -> anyhow::Result<()> {
    if f.halt.is_some() {
        return Ok(());
    }
    let id = rec.job_id.clone();
    let rows = sh
        .store
        .call(move |c| jobs::load_rows(c, &id, 0, u32::MAX))
        .await?;
    f.progress.texts_fetched =
        u32::try_from(rows.iter().filter(|r| r.text_excerpt.is_some()).count()).unwrap_or(0);
    for r in rows.iter().filter(|r| !r.text_settled()) {
        let outcome = match DocId::parse(&r.doc_id) {
            None => Some(Err("некорректный идентификатор документа".to_string())),
            Some(doc_id) => match f.decision(&DocRef::new(params.section, doc_id)).await {
                None => None,
                Some(Ok(d)) => {
                    let header = serde_json::to_string(&d.header).ok();
                    let excerpt = trim_operative(&d.text, EXCERPT_HEAD, EXCERPT_TAIL);
                    Some(Ok((header, excerpt)))
                }
                Some(Err(e)) => Some(Err(ToolError::from(e).message)),
            },
        };
        let Some(outcome) = outcome else {
            break;
        };
        if outcome.is_ok() {
            f.progress.texts_fetched = f.progress.texts_fetched.saturating_add(1);
        }
        let progress_json = f.progress_json();
        let (id, run, idx) = (rec.job_id.clone(), rec.run_id, r.row_index);
        let w = sh
            .store
            .call(move |c| match &outcome {
                Ok((h, t)) => jobs::set_row_text(
                    c,
                    &id,
                    run,
                    idx,
                    h.as_deref(),
                    Some(t),
                    None,
                    Some(&progress_json),
                ),
                Err(e) => {
                    jobs::set_row_text(c, &id, run, idx, None, None, Some(e), Some(&progress_json))
                }
            })
            .await;
        if !f.after_write(w) {
            break;
        }
    }
    Ok(())
}

/// Причина, по которой текст строки не получен, если задание остановлено.
fn missing_text_reason(h: &Halt) -> &'static str {
    match h {
        Halt::Budget => "текст не получен: бюджет задания исчерпан",
        Halt::DailyCap(_) => "текст не получен: исчерпан суточный потолок запросов сервера",
        Halt::Blocked(_) => "текст не получен: sudact ограничил доступ, задание остановлено",
        _ => "текст не получен: задание остановлено",
    }
}

/// Отчёт и завершение задания.
async fn close(
    sh: &Shared,
    rec: &JobRecord,
    params: &JobParams,
    tree: &Tree,
    coll: Option<&Collection>,
    plan_used: u32,
    f: &mut Fetcher,
) -> anyhow::Result<()> {
    if stopped_silently(f) {
        return Ok(());
    }
    let halt = f.halt.clone();
    // У строк без текста — причина, раз задание остановлено.
    if params.with_texts
        && let Some(h) = &halt
        && !matches!(h, Halt::Store(_))
    {
        let reason = missing_text_reason(h).to_string();
        let (id, run) = (rec.job_id.clone(), rec.run_id);
        sh.store
            .call(move |c| {
                let rows = jobs::load_rows(c, &id, 0, u32::MAX)?;
                for r in rows.iter().filter(|r| !r.text_settled()) {
                    jobs::set_row_text(c, &id, run, r.row_index, None, None, Some(&reason), None)?;
                }
                Ok(())
            })
            .await?;
    }
    let empty;
    let coll = match coll {
        Some(c) => c,
        None => {
            empty = Collection {
                parts: Vec::new(),
                rows: Vec::new(),
                duplicates: 0,
                full_listing: params.full_listing(),
            };
            &empty
        }
    };
    let now = sh.now();
    let report = report::build(
        params,
        &sh.cfg,
        tree,
        coll,
        report::Spent {
            job: f.requests_used,
            plan: plan_used,
        },
        halt.as_ref(),
        now.date_naive(),
    );
    let root_error = match (&tree.root().recon, &halt) {
        (Recon::Failed(e), None) => Some(e.clone()),
        _ => None,
    };
    let (state, error) = match (&halt, root_error) {
        (Some(Halt::Blocked(e)), _) => (JobState::Failed, Some(ToolError::from(e.clone()))),
        (Some(Halt::Store(_)), _) => (
            JobState::Failed,
            Some(
                ToolError::internal(
                    "Хранилище заданий не записало состояние: задание остановлено.",
                )
                .with_action("Сообщите владельцу сервера; собранное до остановки — в отчёте."),
            ),
        ),
        (_, Some(e)) => (
            JobState::Failed,
            Some(
                ToolError::new(
                    ErrorCode::UpstreamUnavailable,
                    format!("Число найденного по запросу не получено: {e}. {NOT_ABSENCE}"),
                )
                .with_action(
                    "Повторите позже: sudact_sample_start с теми же параметрами и fresh: true.",
                ),
            ),
        ),
        _ => (JobState::Done, None),
    };
    f.progress.eta_minutes = None;
    f.estimate_total = 0;
    let progress = f.progress.clone();
    finish(sh, rec, state, Some(&report), error.as_ref(), &progress).await
}

async fn finish(
    sh: &Shared,
    rec: &JobRecord,
    state: JobState,
    report: Option<&crate::api::SampleReport>,
    error: Option<&ToolError>,
    progress: &JobProgress,
) -> anyhow::Result<()> {
    let now = sh.now();
    let finished_at = db_time(now);
    let expires_at = db_time(now + sh.retention());
    let report_json = report.map(serde_json::to_string).transpose()?;
    let error_json = error.map(serde_json::to_string).transpose()?;
    let progress_json = serde_json::to_string(progress)?;
    let (id, run) = (rec.job_id.clone(), rec.run_id);
    sh.store
        .call(move |c| {
            jobs::finish_job(
                c,
                &id,
                run,
                state.as_str(),
                finished_at,
                expires_at,
                report_json.as_deref(),
                error_json.as_deref(),
                &progress_json,
            )
        })
        .await?;
    tracing::debug!(
        state = state.as_str(),
        finished_at = %from_db_time(finished_at),
        "задание сбора выборки закрыто"
    );
    Ok(())
}
