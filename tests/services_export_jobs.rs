//! `sudact_export` по `job_id`: строки настоящего задания выборки (подделка
//! источника с синтетическим корпусом), части и веса, отчёт о методике в README.

mod sampling_common;

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use sampling_common::*;
use sudact_mcp::api::*;
use sudact_mcp::assets::Profile;
use sudact_mcp::domain::{Dicts, ErrorCode};
use sudact_mcp::export::{DEFAULT_CAP_BYTES, ExportConfig, LinkStore};
use sudact_mcp::mcp::render::Render;
use sudact_mcp::services::{JobRowsFn, Services, ServicesConfig, ServicesDeps};
use sudact_mcp::upstream::Upstream;

fn rfc3339(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

/// Выгрузка задания по ссылке: токен и срок.
async fn link_export(svc: &Services, job_id: &str) -> (String, DateTime<Utc>, ExportOutput) {
    let out = svc
        .export(
            ExportInput {
                job_id: Some(job_id.to_string()),
                ..ExportInput::default()
            },
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    let token = out
        .zip_url
        .as_deref()
        .and_then(|u| u.strip_prefix("https://mcp.example.org/x/"))
        .and_then(|r| r.strip_suffix("/bundle.zip"))
        .expect("адрес архива")
        .to_string();
    let expires = rfc3339(out.expires_at.as_deref().unwrap());
    (token, expires, out)
}

/// Выгрузка задания несёт его параметры (текст запроса), поэтому живёт не
/// дольше задания: срок ссылки — не позже удаления задания, а удаление
/// задания (`jobs delete`, `fresh: true`, другим процессом) удаляет и её.
#[tokio::test]
async fn link_job_export_never_outlives_its_job() {
    let h = harness(FakeUpstream::new(corpus(&[(2025, 40)]), Quirks::default()));
    // Часы заданий — настоящие: срок задания сравнивается со сроком ссылки.
    h.clock.set(Utc::now());
    let mut i = input();
    i.n = Some(4);
    let (start, st) = run(&h.sampler, i.clone()).await;
    assert_eq!(st.state, JobState::Done);
    let job_id = start.job_id.unwrap();
    let job_expires = rfc3339(st.expires_at.as_deref().unwrap());

    // Срок выгрузки 168 ч, задание удалится через 24 ч.
    let tmp = tempfile::tempdir().unwrap();
    let links = LinkStore::new(
        tmp.path().to_path_buf(),
        Some("https://mcp.example.org".into()),
        std::time::Duration::from_secs(168 * 3600),
        DEFAULT_CAP_BYTES,
    );
    // Как в сборке приложения: удалило задание — обслуживание выгрузок сразу.
    let (l, s) = (links.clone(), h.store.clone());
    h.sampler.on_jobs_removed(Arc::new(move || {
        let (l, s) = (l.clone(), s.clone());
        Box::pin(async move { sudact_mcp::app::sweep_exports(&l, &s).await })
    }));
    let svc = services_to(&h, ExportConfig::Link(links.clone()));

    let (token, expires, out) = link_export(&svc, &job_id).await;
    assert!(expires <= job_expires, "{expires} > {job_expires}");
    assert!(expires > Utc::now() + chrono::Duration::hours(23));
    assert!(
        out.notes.iter().any(|n| n.contains("не дольше задания")),
        "{:?}",
        out.notes
    );
    let readme = links.resolve(&token, "README.md", Utc::now()).unwrap();
    let readme = std::fs::read_to_string(readme.file).unwrap();
    assert!(readme.contains("«текст запроса»: неустойка"));
    // Сроки в ответах — с точностью до секунды.
    let after_job = job_expires + chrono::Duration::seconds(1);
    assert!(links.resolve(&token, "README.md", after_job).is_none());

    // jobs delete — выгрузка удалена сразу.
    h.sampler.delete(&job_id).await.unwrap();
    assert!(links.resolve(&token, "README.md", Utc::now()).is_none());
    assert!(!tmp.path().join(&token).exists());
    let e = svc
        .export(
            ExportInput {
                job_id: Some(job_id.clone()),
                ..ExportInput::default()
            },
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::JobNotFound);

    // fresh: true — выгрузка прежнего исполнения удалена, новая создаётся.
    let (start, _) = run(&h.sampler, i.clone()).await;
    assert_eq!(start.job_id.as_deref(), Some(job_id.as_str()));
    let (old, _, _) = link_export(&svc, &job_id).await;
    let mut again = i.clone();
    again.fresh = Some(true);
    let (start, _) = run(&h.sampler, again).await;
    assert_eq!(start.job_id.as_deref(), Some(job_id.as_str()));
    assert!(
        !tmp.path().join(&old).exists(),
        "выгрузка прежнего исполнения"
    );
    let (new, _, _) = link_export(&svc, &job_id).await;
    assert!(tmp.path().join(&new).exists());

    // Задание удалено другим процессом (команда jobs delete): обслуживание
    // службы находит выгрузку без задания и удаляет её; прочее не трогает.
    let plain = svc
        .export(
            ExportInput {
                items: Some(vec![out.files[0].url.clone()]),
                ..ExportInput::default()
            },
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    let id = job_id.clone();
    h.store
        .call(move |c| sudact_mcp::store::jobs::delete_job(c, &id))
        .await
        .unwrap();
    assert!(tmp.path().join(&new).exists());
    sudact_mcp::app::sweep_exports(&links, &h.store).await;
    assert!(!tmp.path().join(&new).exists());
    let plain_token = plain
        .zip_url
        .as_deref()
        .and_then(|u| u.strip_prefix("https://mcp.example.org/x/"))
        .and_then(|r| r.strip_suffix("/bundle.zip"))
        .unwrap();
    assert!(tmp.path().join(plain_token).exists());
}

fn services(h: &Harness, dir: &std::path::Path) -> Services {
    services_to(
        h,
        ExportConfig::Files {
            dir: dir.to_path_buf(),
        },
    )
}

fn services_to(h: &Harness, export: ExportConfig) -> Services {
    let sampler = h.sampler.clone();
    let job_rows: JobRowsFn = Arc::new(move |job_id, max| {
        let s = sampler.clone();
        Box::pin(async move { s.export_rows(&job_id, max).await })
    });
    let upstream: Arc<dyn Upstream> = h.fake.clone();
    Services::new(ServicesDeps {
        cfg: ServicesConfig {
            profile: Profile::None,
            export,
            ..ServicesConfig::default()
        },
        upstream,
        source: None,
        store: h.store.clone(),
        dicts: Arc::new(Dicts::embedded().clone()),
        jobs_summary: None,
        job_rows: Some(job_rows),
    })
}

#[tokio::test]
async fn job_export_has_rows_weights_and_methodology() {
    let h = harness(FakeUpstream::new(corpus(&[(2025, 40)]), Quirks::default()));
    let mut i = input();
    i.n = Some(6);
    let (start, st) = run(&h.sampler, i).await;
    assert_eq!(st.state, JobState::Done);
    let job_id = start.job_id.unwrap();
    let rows = all_rows(&h.sampler, &job_id).await;
    assert_eq!(rows.len(), 6);

    let tmp = tempfile::tempdir().unwrap();
    let svc = services(&h, tmp.path());
    let out = svc
        .export(
            ExportInput {
                job_id: Some(job_id.clone()),
                text: Some(ExportText::Operative),
                ..ExportInput::default()
            },
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!out.truncated);
    assert!(out.failed.is_empty(), "{:?}", out.failed);
    assert_eq!(out.files.len(), rows.len());
    for (f, r) in out.files.iter().zip(&rows) {
        assert_eq!(f.doc_id, r.card.doc_id);
        assert_eq!(f.part.as_deref(), Some(r.part.as_str()));
        assert_eq!(f.weight, Some(r.weight));
        assert_eq!(f.act_kind.as_deref(), Some("РЕШЕНИЕ"));
    }

    let dir = PathBuf::from(out.dir.as_deref().unwrap());
    let readme = std::fs::read_to_string(dir.join("README.md")).unwrap();
    assert!(readme.contains("## Выборка"));
    assert!(readme.contains("Оценочная статистика по доступной выборке, не генеральная."));
    assert!(readme.contains(&format!(
        "- Задание: {job_id}, состояние: завершено (done)."
    )));
    assert!(readme.contains("Строк в задании: 6; выгружено актов: 6."));
    assert!(
        readme.contains("- Раздел: regular; режим: random_pages; seed: 1; размер выборки n: 6;")
    );
    assert!(readme.contains("- Параметр «текст запроса»: неустойка"));
    let report = st.report.expect("отчёт");
    assert!(readme.contains(&format!(
        "Вес строки: {}",
        report.weight_formula.split_whitespace().collect::<Vec<_>>().join(" ")
    )));
    assert!(readme.contains("Оговорки отчёта:"));

    let csv = std::fs::read_to_string(dir.join("index.csv")).unwrap();
    let lines: Vec<&str> = csv.split("\r\n").filter(|l| !l.is_empty()).collect();
    assert_eq!(lines.len(), 7);
    assert!(lines[0].ends_with(";chars;part;weight"));
    let w = sudact_mcp::export::bundle::fmt_weight(rows[0].weight);
    assert!(lines[1].ends_with(&format!(";{w}")), "{}", lines[1]);

    let text = out.render();
    assert!(
        text.contains(&format!("Выгрузка {}: 6 актов в папке", out.bundle)),
        "{text}"
    );
    assert!(text.contains("; вес "), "{text}");
    assert!(
        !text.contains("Обстоятельства дела"),
        "текст акта в ответе: {text}"
    );

    // Неизвестное задание.
    let e = svc
        .export(
            ExportInput {
                job_id: Some("0000000000000000".into()),
                ..ExportInput::default()
            },
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::JobNotFound);
}
