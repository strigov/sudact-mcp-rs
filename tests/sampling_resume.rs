//! Сбор выборки: продолжение задания после перезапуска без повторных запросов
//! и удаление завершённого задания целиком через срок хранения.

mod sampling_common;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use sampling_common::*;
use sudact_mcp::api::*;
use sudact_mcp::domain::ErrorCode;
use sudact_mcp::sampling::SamplerConfig;

#[tokio::test]
async fn job_resumes_after_restart_without_refetching() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sudact.db");
    let clock = TestClock::new(t0());
    let docs = || corpus(&[(2023, 300), (2024, 300), (2025, 300)]);
    let mut i = input();
    i.n = Some(30);
    // Разведка при запуске — 12 страниц; задание получает ещё пять, шестая зависает.
    let job_id;
    let ok_before: Vec<String>;
    {
        let store = open_store(Some(&path), &clock);
        let fake = Arc::new(FakeUpstream::new(
            docs(),
            Quirks {
                hang_after: Some(17),
                ..Quirks::default()
            },
        ));
        let s = sampler_on(store, fake.clone(), SamplerConfig::default(), &clock, 3000);
        let out = s.start(i.clone(), token()).await.unwrap();
        job_id = out.job_id.unwrap();
        wait_until(|| fake.search_calls() >= 18).await;
        let st = s
            .status(SampleStatusInput {
                job_id: job_id.clone(),
            })
            .await
            .unwrap();
        assert_eq!(st.state, JobState::Running);
        assert_eq!(st.progress.pages_fetched, 5);
        assert_eq!(st.progress.requests_used, 10);
        ok_before = fake.ok_keys();
        assert_eq!(ok_before.len(), 17);
        // «падение» процесса: фасад и исполнитель уничтожены посреди задания
        drop(s);
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    // аренда упавшего процесса истекает, и задание берёт новый
    clock.set(t0() + chrono::Duration::minutes(3));

    let store = open_store(Some(&path), &clock);
    let fake = Arc::new(FakeUpstream::new(docs(), Quirks::default()).with_salt(5));
    let s = sampler_on(store, fake.clone(), SamplerConfig::default(), &clock, 3000);
    tokio::time::timeout(Duration::from_secs(20), s.resume_pending())
        .await
        .expect("задание продолжено")
        .unwrap();
    let st = s
        .status(SampleStatusInput {
            job_id: job_id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(st.state, JobState::Done, "{st:?}");
    let r = st.report.unwrap();
    assert_eq!(r.selected_sum, 30);
    // сохранённые страницы не запрашивались повторно
    let before: HashSet<String> = ok_before.into_iter().collect();
    let after = fake.keys();
    assert!(!after.is_empty());
    assert!(
        after.iter().all(|k| !before.contains(k)),
        "повторно запрошены сохранённые страницы"
    );
    // учёт запросов продолжился с места остановки
    assert_eq!(r.requests_used, (5 + after.len() as u32) * 2 + 30);
    assert_eq!(fake.decision_calls(), 30);

    // та же выборка, что и без перезапуска
    let h = harness(FakeUpstream::new(docs(), Quirks::default()));
    let (_, plain) = run(&h.sampler, i.clone()).await;
    let ids = |rows: Vec<SampleRow>| -> Vec<(String, f64)> {
        rows.into_iter()
            .map(|r| (r.card.doc_id.to_string(), r.weight))
            .collect()
    };
    assert_eq!(
        ids(all_rows(&s, &job_id).await),
        ids(all_rows(&h.sampler, &plain.job_id).await)
    );
    // повторный вызов — продолжать нечего
    tokio::time::timeout(Duration::from_secs(5), s.resume_pending())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn resume_keeps_fetched_texts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sudact.db");
    let clock = TestClock::new(t0());
    let docs = || corpus(&[(2025, 300)]);
    let mut i = input();
    i.n = Some(6);
    let job_id;
    {
        // 1 (разведка) + 3 страницы отбора, затем тексты; запрос текста не зависает,
        // поэтому «падение» имитируется отменой исполнителя после первых текстов
        let store = open_store(Some(&path), &clock);
        let fake = Arc::new(FakeUpstream::new(docs(), Quirks::default()));
        let s = sampler_on(
            store.clone(),
            fake.clone(),
            SamplerConfig::default(),
            &clock,
            3000,
        );
        let (_, st) = run(&s, i.clone()).await;
        job_id = st.job_id;
        assert_eq!(fake.decision_calls(), 6);
        // вернём задание в «прерванное» состояние: два текста не получены
        let id = job_id.clone();
        store
            .call(move |c| {
                c.execute(
                    "UPDATE jobs SET state = 'running', finished_at = NULL, expires_at = NULL,
                         report_json = NULL WHERE job_id = ?1",
                    [&id],
                )?;
                c.execute(
                    "UPDATE job_rows SET header_json = NULL, text_excerpt = NULL
                     WHERE job_id = ?1 AND row_index >= 4",
                    [&id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }
    let store = open_store(Some(&path), &clock);
    let fake = Arc::new(FakeUpstream::new(docs(), Quirks::default()));
    let s = sampler_on(store, fake.clone(), SamplerConfig::default(), &clock, 3000);
    s.resume_pending().await.unwrap();
    let st = s
        .status(SampleStatusInput {
            job_id: job_id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(st.state, JobState::Done);
    // ни одной страницы и только два текста
    assert_eq!(fake.search_calls(), 0);
    assert_eq!(fake.decision_calls(), 2);
    let rows = s
        .rows(SampleRowsInput {
            job_id: job_id.clone(),
            offset: Some(0),
            with_text: Some(true),
        })
        .await
        .unwrap();
    assert!(rows.rows.iter().all(|r| r.text_excerpt.is_some()));
}

#[tokio::test]
async fn finished_job_is_deleted_after_retention() {
    let h = harness(FakeUpstream::new(corpus(&[(2025, 300)]), Quirks::default()));
    let mut i = input();
    i.n = Some(4);
    let (_, st) = run(&h.sampler, i.clone()).await;
    let id = st.job_id.clone();
    let finished =
        chrono::DateTime::parse_from_rfc3339(st.finished_at.as_deref().unwrap()).unwrap();
    let expires = chrono::DateTime::parse_from_rfc3339(st.expires_at.as_deref().unwrap()).unwrap();
    assert_eq!(expires - finished, chrono::Duration::hours(24));
    let counts = |store: sudact_mcp::store::Store| async move {
        store
            .call(|c| {
                let mut v = Vec::new();
                for t in ["jobs", "job_parts", "job_pages", "job_rows"] {
                    let n: i64 =
                        c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))?;
                    v.push(n);
                }
                Ok(v)
            })
            .await
            .unwrap()
    };
    let before = counts(h.store.clone()).await;
    assert!(before.iter().all(|&n| n > 0), "{before:?}");
    // за час до срока — на месте
    h.clock.set(t0() + chrono::Duration::hours(23));
    h.store.evict_expired().await.unwrap();
    assert!(
        h.sampler
            .status(SampleStatusInput { job_id: id.clone() })
            .await
            .is_ok()
    );
    // после срока — удалено целиком, вместе с параметрами
    h.clock.set(t0() + chrono::Duration::hours(25));
    let stats = h.store.evict_expired().await.unwrap();
    assert!(stats.hook_rows > 0);
    assert_eq!(counts(h.store.clone()).await, vec![0, 0, 0, 0]);
    let e = h
        .sampler
        .status(SampleStatusInput { job_id: id.clone() })
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::JobNotFound);
    // новый запуск с теми же параметрами собирает заново
    let out = h.sampler.start(i, token()).await.unwrap();
    assert!(!out.existing);
    assert_eq!(out.job_id.as_deref(), Some(id.as_str()));
}

#[tokio::test]
async fn unfinished_job_is_not_evicted() {
    let q = Quirks {
        hang_after: Some(1),
        ..Quirks::default()
    };
    let h = harness(FakeUpstream::new(corpus(&[(2025, 300)]), q));
    let out = h.sampler.start(input(), token()).await.unwrap();
    let id = out.job_id.unwrap();
    let fake = h.fake.clone();
    wait_until(|| fake.search_calls() >= 2).await;
    h.clock.set(t0() + chrono::Duration::days(30));
    h.store.evict_expired().await.unwrap();
    let st = h
        .sampler
        .status(SampleStatusInput { job_id: id.clone() })
        .await
        .unwrap();
    assert_eq!(st.state, JobState::Running);
    h.sampler.cancel(&id).await.unwrap();
}

/// Короткая аренда и частая проверка очереди: тесты не ждут минутами.
fn lease_cfg() -> SamplerConfig {
    SamplerConfig {
        lease_ttl: Duration::from_millis(400),
        poll_interval: Duration::from_millis(20),
        ..SamplerConfig::default()
    }
}

async fn state_of(s: &sudact_mcp::sampling::Sampler, id: &str) -> JobState {
    s.status(SampleStatusInput { job_id: id.into() })
        .await
        .unwrap()
        .state
}

#[tokio::test]
async fn two_processes_do_not_run_one_job() {
    // Два процесса `serve` на одной базе (по сеансу клиента на каждый).
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sudact.db");
    let clock = TestClock::new(t0());
    let docs = || corpus(&[(2025, 300)]);
    let mut i = input();
    i.n = Some(10);
    // Процесс A: разведка при запуске — запрос 1; первая страница отбора зависает.
    let fake_a = Arc::new(FakeUpstream::new(
        docs(),
        Quirks {
            hang_after: Some(1),
            ..Quirks::default()
        },
    ));
    let a = sampler_on(
        open_store(Some(&path), &clock),
        fake_a.clone(),
        lease_cfg(),
        &clock,
        3000,
    );
    let id = a.start(i.clone(), token()).await.unwrap().job_id.unwrap();
    wait_until(|| fake_a.search_calls() >= 2).await;
    // Время уходит дальше срока первой аренды: A продлевает её, пока работает.
    clock.set(t0() + chrono::Duration::seconds(10));
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Процесс B открывает ту же базу и продолжает «прерванные» задания.
    let fake_b = Arc::new(FakeUpstream::new(docs(), Quirks::default()));
    let b = sampler_on(
        open_store(Some(&path), &clock),
        fake_b.clone(),
        lease_cfg(),
        &clock,
        3000,
    );
    drop(b.resume_pending());
    // Своё задание B ставит в очередь, но не начинает, пока A выполняет своё.
    let mut j = i.clone();
    j.seed = Some(2);
    let id_b = b.start(j, token()).await.unwrap().job_id.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // у B — только разведка при запуске своего задания; задание A он не трогал
    assert_eq!(fake_b.search_calls(), 1);
    assert_eq!(fake_b.decision_calls(), 0);
    assert_eq!(state_of(&b, &id).await, JobState::Running);
    assert_eq!(state_of(&b, &id_b).await, JobState::Queued);

    // A «упал»: его аренда истекает, B продолжает задание A с места остановки,
    // затем выполняет своё.
    drop(a);
    clock.set(t0() + chrono::Duration::seconds(20));
    let st = wait_finished(&b, &id).await;
    assert_eq!(st.state, JobState::Done, "{st:?}");
    let r = st.report.unwrap();
    assert_eq!(r.selected_sum, 10);
    assert!(r.requests_used <= r.budget);
    let st_b = wait_finished(&b, &id_b).await;
    assert_eq!(st_b.state, JobState::Done, "{st_b:?}");
    // первую страницу (разведка при запуске A) B не запрашивал повторно:
    // единственный запрос — разведка своего задания
    assert_eq!(fake_b.page_requests(None, 1), 1);
}

#[tokio::test]
async fn runner_that_lost_its_lease_stops() {
    let q = Quirks {
        text_delay: Some(Duration::from_secs(30)),
        ..Quirks::default()
    };
    let h = harness_with(FakeUpstream::new(corpus(&[(2025, 300)]), q), lease_cfg());
    let mut i = input();
    i.n = Some(3);
    let id = h.sampler.start(i, token()).await.unwrap().job_id.unwrap();
    let fake = h.fake.clone();
    wait_until(|| fake.decision_calls() >= 1).await;
    // Аренду взял другой процесс (её срок у него — минута).
    let until = sudact_mcp::store::db_time(t0() + chrono::Duration::seconds(60));
    let jid = id.clone();
    h.store
        .call(move |c| {
            c.execute(
                "UPDATE jobs SET lease_owner = 'other', lease_until = ?2 WHERE job_id = ?1",
                rusqlite::params![jid, until],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    // Исполнитель заметил потерю аренды и остановился, не дожидаясь текста;
    // пока чужая аренда действует, задание не берёт.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(h.fake.decision_calls(), 1);
    // Чужая аренда истекла (тот процесс упал): задание снова берётся и
    // продолжается — с того же текста.
    h.clock.set(t0() + chrono::Duration::seconds(120));
    let fake = h.fake.clone();
    wait_until(|| fake.decision_calls() >= 2).await;
    assert_eq!(state_of(&h.sampler, &id).await, JobState::Running);
    h.sampler.cancel(&id).await.unwrap();
}

#[tokio::test]
async fn cancel_from_another_process_writes_report() {
    // Сервер выполняет задание (тексты идут медленно); `jobs cancel` — другой
    // процесс на той же базе.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sudact.db");
    let clock = TestClock::new(t0());
    let fake = Arc::new(FakeUpstream::new(
        corpus(&[(2025, 300)]),
        Quirks {
            text_delay: Some(Duration::from_secs(30)),
            ..Quirks::default()
        },
    ));
    let server = sampler_on(
        open_store(Some(&path), &clock),
        fake.clone(),
        lease_cfg(),
        &clock,
        3000,
    );
    let mut i = input();
    i.n = Some(6);
    let id = server.start(i, token()).await.unwrap().job_id.unwrap();
    let f = fake.clone();
    wait_until(|| f.decision_calls() >= 1).await;

    let cli_fake = Arc::new(FakeUpstream::new(Vec::new(), Quirks::default()));
    let cli = sampler_on(
        open_store(Some(&path), &clock),
        cli_fake.clone(),
        SamplerConfig::default(),
        &clock,
        3000,
    );
    let c = cli.cancel(&id).await.unwrap();
    assert_eq!(c.state, JobState::Cancelled);
    let r = c.report.expect("отчёт по собранному до отмены");
    assert!(r.caveats[0].contains("не генеральная"));
    assert!(r.caveats.iter().any(|c| c.contains("Задание отменено")));
    assert_eq!(r.selected_sum, 6);
    // отчёт построен по сохранённым страницам, без запросов к сайту
    assert_eq!(cli_fake.search_calls() + cli_fake.decision_calls(), 0);
    // сервер видит то же; исполнитель сервера остановился и тексты не запрашивает
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.decision_calls(), 1);
    let st = server
        .status(SampleStatusInput { job_id: id.clone() })
        .await
        .unwrap();
    assert_eq!(st.state, JobState::Cancelled);
    assert_eq!(st.report, Some(r));
    let rows = server
        .rows(SampleRowsInput {
            job_id: id.clone(),
            offset: None,
            with_text: Some(true),
        })
        .await
        .unwrap();
    assert!(rows.rows.iter().all(|r| r.text_error.is_some()));
    assert!(rows.notes.is_empty(), "{:?}", rows.notes);
}

#[tokio::test]
async fn cancelled_rows_without_report_carry_caveats() {
    // Отчёт отменённого задания не построен (например, сервер был выключен и
    // строки не сошлись): при чтении — обязательные оговорки.
    let h = harness(FakeUpstream::new(corpus(&[(2025, 300)]), Quirks::default()));
    let mut i = input();
    i.n = Some(4);
    let (_, st) = run(&h.sampler, i).await;
    let id = st.job_id.clone();
    h.store
        .call(move |c| {
            c.execute(
                "UPDATE jobs SET state = 'cancelled', report_json = NULL WHERE job_id = ?1",
                [&id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let st = h
        .sampler
        .status(SampleStatusInput {
            job_id: st.job_id.clone(),
        })
        .await
        .unwrap();
    assert!(st.report.is_none());
    assert!(st.notes.iter().any(|n| n.contains("не генеральная")));
    let rows = h
        .sampler
        .rows(SampleRowsInput {
            job_id: st.job_id.clone(),
            offset: None,
            with_text: Some(false),
        })
        .await
        .unwrap();
    assert_eq!(rows.total_rows, 4);
    assert!(rows.notes.iter().any(|n| n.contains("не генеральная")));
}
