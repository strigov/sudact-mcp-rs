//! Сбор выборки: квоты, воспроизводимость (Д5), веса, неполные страницы (Д1),
//! блокировка, бюджет, повторный запуск, строки, отмена.

mod sampling_common;

use sampling_common::*;
use sudact_mcp::api::*;
use sudact_mcp::domain::ErrorCode;
use sudact_mcp::sampling::SamplerConfig;

fn no_texts(mut i: SampleStartInput) -> SampleStartInput {
    i.with_texts = Some(false);
    i
}

#[tokio::test]
async fn quotas_without_floor_of_one() {
    // 495 + 5 + 1: малые окна не получают «хотя бы один» акт (Д6)
    let docs = corpus(&[(2023, 1), (2024, 5), (2025, 495)]);
    let h = harness(FakeUpstream::new(docs, Quirks::default()));
    let mut i = no_texts(input());
    i.n = Some(20);
    let (_, st) = run(&h.sampler, i).await;
    let r = st.report.unwrap();
    let q = |l: &str| r.parts.iter().find(|p| p.label == l).unwrap().quota;
    assert_eq!((q("2023"), q("2024"), q("2025")), (0, 0, 20));
    assert_eq!(r.parts.iter().map(|p| p.quota).sum::<u32>(), 20);
    assert_eq!(r.selected_sum, 20);
    // разведка при запуске (12 страниц) в бюджет задания не входит, но названа
    assert!(r.caveats.iter().any(|c| c.contains("около 24 запросов")));
}

async fn sample(fake: FakeUpstream, seed: u64) -> Vec<(String, f64, String)> {
    let h = harness(fake);
    let mut i = no_texts(input());
    i.seed = Some(seed);
    let (_, st) = run(&h.sampler, i).await;
    assert_eq!(st.state, JobState::Done);
    all_rows(&h.sampler, &st.job_id)
        .await
        .into_iter()
        .map(|r| (r.card.doc_id.to_string(), r.weight, r.part))
        .collect()
}

#[tokio::test]
async fn same_seed_same_rows_despite_shuffled_order() {
    let docs = || corpus(&[(2023, 300), (2024, 437), (2025, 350)]);
    let a = sample(FakeUpstream::new(docs(), Quirks::default()), 5).await;
    let b = sample(
        FakeUpstream::new(docs(), Quirks::default()).with_salt(17),
        5,
    )
    .await;
    assert_eq!(a.len(), 50);
    assert_eq!(a, b);
    let c = sample(FakeUpstream::new(docs(), Quirks::default()), 6).await;
    assert_eq!(c.len(), 50);
    assert_ne!(a, c);
    // повтор с fresh на той же подделке (порядок карточек снова другой)
    let h = harness(FakeUpstream::new(docs(), Quirks::default()).with_salt(3));
    let mut i = no_texts(input());
    i.seed = Some(5);
    let (_, st) = run(&h.sampler, i.clone()).await;
    i.fresh = Some(true);
    let (out, st2) = run(&h.sampler, i).await;
    assert!(!out.existing);
    assert_eq!(st.job_id, st2.job_id);
    let rows: Vec<_> = all_rows(&h.sampler, &st2.job_id)
        .await
        .into_iter()
        .map(|r| (r.card.doc_id.to_string(), r.weight, r.part))
        .collect();
    assert_eq!(rows, a);
}

#[tokio::test]
async fn weights_estimate_found() {
    // десять лет по ~300 актов, неполные последние страницы
    let counts = [295, 312, 288, 301, 333, 276, 299, 305, 290, 301];
    let years: Vec<(i32, usize)> = (2017..=2026).zip(counts).collect();
    let total: usize = counts.iter().sum();
    let cfg = SamplerConfig {
        max_n: 200,
        ..SamplerConfig::default()
    };
    let h = harness_with(FakeUpstream::new(corpus(&years), Quirks::default()), cfg);
    let mut i = no_texts(input());
    i.n = Some(200);
    let (_, st) = run(&h.sampler, i).await;
    let r = st.report.unwrap();
    assert_eq!(r.selected_sum, 200);
    let rows = all_rows(&h.sampler, &st.job_id).await;
    assert_eq!(rows.len(), 200);
    let sum: f64 = rows.iter().map(|r| r.weight).sum();
    let rel = (sum - total as f64).abs() / total as f64;
    assert!(rel < 0.05, "Σw = {sum}, найдено {total}");
    // средний вес части — по её строкам
    for p in r.parts.iter().filter(|p| p.selected > 0) {
        let ws: Vec<f64> = rows
            .iter()
            .filter(|row| row.part == p.label)
            .map(|row| row.weight)
            .collect();
        let mean = ws.iter().sum::<f64>() / ws.len() as f64;
        assert!((p.weight.unwrap() - mean).abs() < 1e-9);
    }
    // строки уникальны
    let mut ids: Vec<String> = rows.iter().map(|r| r.card.doc_id.to_string()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 200);
}

#[tokio::test]
async fn failing_page_marks_part_incomplete() {
    // n = 60: выбраны все 30 страниц; седьмая не получается и после повтора
    let q = Quirks {
        failing: vec![(None, 7, usize::MAX)],
        ..Quirks::default()
    };
    let h = harness(FakeUpstream::new(corpus(&[(2025, 300)]), q));
    let mut i = no_texts(input());
    i.n = Some(60);
    let (_, st) = run(&h.sampler, i).await;
    assert_eq!(st.state, JobState::Done);
    let r = st.report.unwrap();
    let p = &r.parts[0];
    assert!(p.incomplete);
    assert_eq!(p.pages_fetched, 29);
    assert_eq!(p.selected, 58);
    assert!(p.notes.iter().any(|n| n.contains("7")));
    assert!(r.caveats.iter().any(|c| c.contains("Не завершены части")));
    // повтор — ровно один
    assert_eq!(h.fake.page_requests(None, 7), 2);
    // вес учитывает только полученные страницы: Σw = 300
    let rows = all_rows(&h.sampler, &st.job_id).await;
    let sum: f64 = rows.iter().map(|r| r.weight).sum();
    assert!((sum - 300.0).abs() < 1e-6, "{sum}");

    // временный сбой повтором исправляется
    let q = Quirks {
        failing: vec![(None, 7, 1)],
        ..Quirks::default()
    };
    let h = harness(FakeUpstream::new(corpus(&[(2025, 300)]), q));
    let mut i = no_texts(input());
    i.n = Some(60);
    let (_, st) = run(&h.sampler, i).await;
    let p = &st.report.unwrap().parts[0];
    assert!(!p.incomplete);
    assert_eq!(p.selected, 60);
    assert_eq!(h.fake.page_requests(None, 7), 2);
}

#[tokio::test]
async fn blocked_fails_with_partial_report() {
    let docs = corpus(&[(2023, 300), (2024, 300), (2025, 300)]);
    // разведка — 12 страниц при запуске; задание получает ещё три, затем капча
    let q = Quirks {
        block_after: Some(15),
        ..Quirks::default()
    };
    let h = harness(FakeUpstream::new(docs, q));
    let (_, st) = run(&h.sampler, input()).await;
    assert_eq!(st.state, JobState::Failed);
    let e = st.error.expect("ошибка задания");
    assert_eq!(e.code, ErrorCode::UpstreamBlocked);
    let r = st.report.expect("отчёт по собранному");
    assert!(r.parts.iter().any(|p| p.incomplete));
    assert!(r.selected_sum < 50);
    assert!(r.caveats.iter().any(|c| c.contains("ограничил доступ")));
    assert!(st.expires_at.is_some());
    // строки без текстов объясняют, почему текста нет
    let page = h
        .sampler
        .rows(SampleRowsInput {
            job_id: st.job_id.clone(),
            offset: None,
            with_text: None,
        })
        .await
        .unwrap();
    assert!(page.total_rows > 0);
    assert!(page.rows.iter().all(|r| {
        r.text_error
            .as_deref()
            .is_some_and(|e| e.contains("ограничил"))
    }));
    assert_eq!(h.fake.decision_calls(), 0);
}

#[tokio::test]
async fn budget_exhaustion_finishes_with_collected() {
    // Каждая страница, кроме первой, сначала сбоит: повторы съедают бюджет.
    let q = Quirks {
        failing: (2..=30).map(|p| (None, p, 1)).collect(),
        ..Quirks::default()
    };
    let h = harness(FakeUpstream::new(corpus(&[(2025, 300)]), q));
    let mut i = input();
    i.n = Some(10);
    let plan = h.sampler.start(dry(i.clone()), token()).await.unwrap();
    assert!(plan.plan.fits_budget);
    i.max_requests = Some(plan.plan.requests_estimate);
    let (_, st) = run(&h.sampler, i).await;
    assert_eq!(st.state, JobState::Done);
    let r = st.report.unwrap();
    assert!(r.budget_exhausted);
    assert!(r.requests_used <= r.budget);
    assert!(r.caveats.iter().any(|c| c.contains("Бюджет задания")));
    let page = h
        .sampler
        .rows(SampleRowsInput {
            job_id: st.job_id.clone(),
            offset: Some(0),
            with_text: Some(true),
        })
        .await
        .unwrap();
    let mut rows = page.rows;
    rows.extend(
        h.sampler
            .rows(SampleRowsInput {
                job_id: st.job_id.clone(),
                offset: Some(5),
                with_text: Some(true),
            })
            .await
            .unwrap()
            .rows,
    );
    assert_eq!(rows.len(), 10);
    assert!(rows.iter().any(|r| r.text_excerpt.is_some()));
    assert!(rows.iter().any(|r| {
        r.text_error
            .as_deref()
            .is_some_and(|e| e.contains("бюджет"))
    }));
}

#[tokio::test]
async fn daily_cap_stops_job() {
    let q = Quirks {
        daily_cap_after: Some(20),
        ..Quirks::default()
    };
    let h = harness(FakeUpstream::new(corpus(&[(2025, 300)]), q));
    let (_, st) = run(&h.sampler, input()).await;
    assert_eq!(st.state, JobState::Done);
    let r = st.report.unwrap();
    assert!(r.budget_exhausted);
    assert!(r.caveats.iter().any(|c| c.contains("суточный потолок")));
}

#[tokio::test]
async fn text_failure_is_recorded_per_row() {
    let docs = corpus(&[(2025, 50)]);
    let bad = {
        let f = FakeUpstream::new(docs.clone(), Quirks::default());
        let h = harness(f);
        let mut i = input();
        i.n = Some(3);
        let (_, st) = run(&h.sampler, i).await;
        all_rows(&h.sampler, &st.job_id).await[1]
            .card
            .doc_id
            .to_string()
    };
    let q = Quirks {
        failing_texts: vec![bad.clone()],
        ..Quirks::default()
    };
    let h = harness(FakeUpstream::new(docs, q));
    let mut i = input();
    i.n = Some(3);
    let (_, st) = run(&h.sampler, i).await;
    assert_eq!(st.state, JobState::Done);
    let rows = h
        .sampler
        .rows(SampleRowsInput {
            job_id: st.job_id.clone(),
            offset: None,
            with_text: None,
        })
        .await
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 3);
    for r in &rows {
        if r.card.doc_id.as_str() == bad {
            assert!(r.text_excerpt.is_none());
            assert!(r.text_error.as_deref().unwrap().contains("недоступен"));
        } else {
            let t = r.text_excerpt.as_deref().unwrap();
            assert!(t.contains("РЕШИЛ"));
            assert_eq!(
                r.header.as_ref().unwrap().act_kind.as_ref().unwrap().value,
                "РЕШЕНИЕ"
            );
        }
    }
    assert_eq!(st.progress.texts_fetched, 2);
}

#[tokio::test]
async fn existing_job_is_reused_until_fresh() {
    let h = harness(FakeUpstream::new(corpus(&[(2025, 300)]), Quirks::default()));
    let mut i = no_texts(input());
    i.n = Some(10);
    let (first, st) = run(&h.sampler, i.clone()).await;
    let id = first.job_id.unwrap();
    let calls = h.fake.search_calls();
    let again = h.sampler.start(i.clone(), token()).await.unwrap();
    assert!(again.existing);
    assert_eq!(again.job_id.as_deref(), Some(id.as_str()));
    assert_eq!(again.state, Some(JobState::Done));
    assert_eq!(again.plan, first.plan);
    assert_eq!(h.fake.search_calls(), calls);
    // другой seed — другое задание
    let mut j = i.clone();
    j.seed = Some(9);
    let other = h.sampler.start(j, token()).await.unwrap();
    assert_ne!(other.job_id.as_deref(), Some(id.as_str()));
    wait_finished(&h.sampler, other.job_id.as_deref().unwrap()).await;
    // fresh: задание собирается заново под тем же номером
    i.fresh = Some(true);
    let fresh = h.sampler.start(i, token()).await.unwrap();
    assert!(!fresh.existing);
    assert_eq!(fresh.job_id.as_deref(), Some(id.as_str()));
    assert_eq!(fresh.state, Some(JobState::Queued));
    let st2 = wait_finished(&h.sampler, &id).await;
    assert_eq!(st2.state, JobState::Done);
    assert_eq!(st.report.unwrap().parts, st2.report.unwrap().parts);
    let list = h.sampler.list().await.unwrap();
    assert_eq!(list.len(), 2);
    assert!(list.iter().all(|s| s.report.is_none()));
    let summary = h.sampler.summary().await.unwrap();
    assert_eq!(summary["done"], 2);
    assert_eq!(summary["total"], 2);
}

#[tokio::test]
async fn rows_are_paged_by_5_and_50() {
    let h = harness(FakeUpstream::new(corpus(&[(2025, 300)]), Quirks::default()));
    let mut i = input();
    i.n = Some(12);
    let (_, st) = run(&h.sampler, i).await;
    let id = st.job_id.clone();
    let rows = |offset: Option<u32>, with_text: Option<bool>| {
        let s = h.sampler.clone();
        let id = id.clone();
        async move {
            s.rows(SampleRowsInput {
                job_id: id,
                offset,
                with_text,
            })
            .await
            .unwrap()
        }
    };
    let p = rows(None, None).await;
    assert_eq!(p.total_rows, 12);
    assert_eq!(p.rows.len(), 5);
    assert_eq!(p.next_offset, Some(5));
    assert!(!p.truncated);
    assert!(
        p.rows
            .iter()
            .all(|r| r.text_excerpt.is_some() && r.header.is_some())
    );
    assert_eq!(p.rows[0].index, 0);
    let p = rows(Some(10), Some(true)).await;
    assert_eq!(p.rows.len(), 2);
    assert_eq!(p.next_offset, None);
    assert_eq!(p.rows[0].index, 10);
    let p = rows(None, Some(false)).await;
    assert_eq!(p.rows.len(), 12);
    assert_eq!(p.next_offset, None);
    assert!(
        p.rows
            .iter()
            .all(|r| r.text_excerpt.is_none() && r.header.is_none())
    );
    assert!(p.rows.iter().all(|r| r.weight > 0.0 && !r.part.is_empty()));
    let p = rows(Some(40), None).await;
    assert!(p.rows.is_empty());
    assert!(p.notes.iter().any(|n| n.contains("за пределами")));
}

#[tokio::test]
async fn unknown_job() {
    let h = harness(FakeUpstream::new(corpus(&[(2025, 10)]), Quirks::default()));
    let id = "0123456789abcdef";
    let e = h
        .sampler
        .status(SampleStatusInput { job_id: id.into() })
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::JobNotFound);
    let e = h
        .sampler
        .rows(SampleRowsInput {
            job_id: id.into(),
            offset: None,
            with_text: None,
        })
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::JobNotFound);
    assert_eq!(
        h.sampler.cancel(id).await.unwrap_err().code,
        ErrorCode::JobNotFound
    );
    assert_eq!(
        h.sampler.delete(id).await.unwrap_err().code,
        ErrorCode::JobNotFound
    );
}

#[tokio::test]
async fn cancel_running_and_queued_jobs() {
    // запрос 1 — план второго задания, 2 — разведка первого при запуске;
    // третий (первая страница отбора первого задания) зависает
    let q = Quirks {
        hang_after: Some(2),
        ..Quirks::default()
    };
    let h = harness(FakeUpstream::new(corpus(&[(2025, 300)]), q));
    let mut j = input();
    j.seed = Some(2);
    h.sampler.start(dry(j.clone()), token()).await.unwrap();
    let a = h.sampler.start(input(), token()).await.unwrap();
    let a_id = a.job_id.unwrap();
    let fake = h.fake.clone();
    wait_until(|| fake.search_calls() >= 3).await;
    // второе задание (разведка — из плана) ждёт очереди
    let b = h.sampler.start(j, token()).await.unwrap();
    let b_id = b.job_id.unwrap();
    assert_eq!(h.fake.search_calls(), 3);
    let status = |id: &str| {
        let s = h.sampler.clone();
        let id = id.to_string();
        async move { s.status(SampleStatusInput { job_id: id }).await }
    };
    assert_eq!(status(&b_id).await.unwrap().state, JobState::Queued);
    let st = status(&a_id).await.unwrap();
    assert_eq!(st.state, JobState::Running);
    assert!(st.expires_at.is_none());
    let c = h.sampler.cancel(&b_id).await.unwrap();
    assert_eq!(c.state, JobState::Cancelled);
    assert!(c.expires_at.is_some());
    let c = h.sampler.cancel(&a_id).await.unwrap();
    assert_eq!(c.state, JobState::Cancelled);
    assert!(c.notes[0].contains("отменено"));
    // повторная отмена — без ошибки: задание уже завершено
    let c = h.sampler.cancel(&a_id).await.unwrap();
    assert!(c.notes[0].contains("уже завершено"));
    // исполнитель остановился и отменённое задание из очереди не взял
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(h.fake.search_calls(), 3);
    assert_eq!(status(&a_id).await.unwrap().state, JobState::Cancelled);
    let summary = h.sampler.summary().await.unwrap();
    assert_eq!(summary["cancelled"], 2);
    assert_eq!(summary["running"], 0);
    h.sampler.delete(&a_id).await.unwrap();
    assert_eq!(
        status(&a_id).await.unwrap_err().code,
        ErrorCode::JobNotFound
    );
}
