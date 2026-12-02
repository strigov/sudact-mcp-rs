//! `sudact_export` по `job_id`: строки настоящего задания выборки (подделка
//! источника с синтетическим корпусом), части и веса, отчёт о методике в README.

mod sampling_common;

use std::path::PathBuf;
use std::sync::Arc;

use sampling_common::*;
use sudact_mcp::api::*;
use sudact_mcp::assets::Profile;
use sudact_mcp::domain::{Dicts, ErrorCode};
use sudact_mcp::export::ExportConfig;
use sudact_mcp::mcp::render::Render;
use sudact_mcp::services::{JobRowsFn, Services, ServicesConfig, ServicesDeps};
use sudact_mcp::upstream::Upstream;

fn services(h: &Harness, dir: &std::path::Path) -> Services {
    let sampler = h.sampler.clone();
    let job_rows: JobRowsFn = Arc::new(move |job_id, max| {
        let s = sampler.clone();
        Box::pin(async move { s.export_rows(&job_id, max).await })
    });
    let upstream: Arc<dyn Upstream> = h.fake.clone();
    Services::new(ServicesDeps {
        cfg: ServicesConfig {
            profile: Profile::None,
            export: ExportConfig::Files {
                dir: dir.to_path_buf(),
            },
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
