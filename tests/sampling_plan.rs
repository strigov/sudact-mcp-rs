//! Сбор выборки: проверка параметров, план (`dry_run`), разведка и дробление,
//! сверка сумм (Д4), сбой фильтра дат (Д9), усечённые части и нижние границы (Д8).

mod sampling_common;

use sampling_common::*;
use sudact_mcp::api::*;
use sudact_mcp::domain::{ErrorCode, Section};
use sudact_mcp::sampling::SamplerConfig;

#[tokio::test]
async fn validation_errors() {
    let h = harness(FakeUpstream::new(corpus(&[(2025, 100)]), Quirks::default()));
    let err = |i| {
        let s = h.sampler.clone();
        async move { s.start(i, token()).await.unwrap_err() }
    };
    let mut i = input();
    i.section = Section::Law;
    assert_eq!(err(i).await.code, ErrorCode::InvalidArgument);
    for n in [0, 201] {
        let mut i = input();
        i.n = Some(n);
        assert_eq!(err(i).await.code, ErrorCode::InvalidArgument);
    }
    let mut i = input();
    i.query = None;
    i.date_from = Some("2025-01-01".into());
    let e = err(i).await;
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(e.message.contains("query"));
    // у ВС нет фильтра региона: задание одного раздела не отбрасывает фильтр молча
    let mut i = input();
    i.section = Section::Vsrf;
    i.area = Some("Москва".into());
    let e = err(i).await;
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(e.message.contains("area"), "{}", e.message);
    let mut i = input();
    i.area = Some("Масковская обл".into());
    assert_eq!(err(i).await.code, ErrorCode::UnknownFilterValue);
    let mut i = input();
    i.max_requests = Some(0);
    assert_eq!(err(i).await.code, ErrorCode::InvalidArgument);
    // ничего не запрошено у сайта
    assert_eq!(h.fake.search_calls(), 0);
}

#[tokio::test]
async fn article_is_canonicalized() {
    let canon = "Статья 333. Уменьшение неустойки(ГК РФ)".to_string();
    // ни одного варианта
    let h = harness(FakeUpstream::new(corpus(&[(2025, 100)]), Quirks::default()));
    let mut i = input();
    i.article = Some("333 ГК".into());
    let e = h.sampler.start(i.clone(), token()).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownFilterValue);
    // несколько вариантов — список, без поиска
    let q = Quirks {
        article_variants: vec![canon.clone(), "Статья 333.1. Другое(НК РФ)".into()],
        ..Quirks::default()
    };
    let h = harness(FakeUpstream::new(corpus(&[(2025, 100)]), q.clone()));
    let mut vague = i.clone();
    vague.article = Some("333".into());
    let e = h.sampler.start(vague, token()).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert_eq!(e.suggestions.len(), 2);
    assert_eq!(h.fake.search_calls(), 0);
    // номер и кодекс совпали у одного варианта из нескольких — берётся он
    let h = harness(FakeUpstream::new(corpus(&[(2025, 100)]), q));
    let mut j = i.clone();
    j.n = Some(4);
    let (_, st) = run(&h.sampler, j).await;
    assert_eq!(
        st.report.unwrap().query.article.as_deref(),
        Some(canon.as_str())
    );
    // один вариант — канонический вид уходит на сайт и в отчёт
    let q = Quirks {
        article_variants: vec![canon.clone()],
        ..Quirks::default()
    };
    let h = harness(FakeUpstream::new(corpus(&[(2025, 100)]), q));
    i.n = Some(4);
    let (_, st) = run(&h.sampler, i.clone()).await;
    assert_eq!(
        st.report.unwrap().query.article.as_deref(),
        Some(canon.as_str())
    );
    // канонический вид не требует автодополнения
    let calls = h.fake.article_calls();
    let mut j = i.clone();
    j.article = Some(canon.clone());
    j.dry_run = Some(true);
    h.sampler.start(j, token()).await.unwrap();
    assert_eq!(h.fake.article_calls(), calls);
}

#[tokio::test]
async fn dry_run_plan_numbers_and_reuse() {
    // 600 актов в трёх годах: окна лет без дробления
    let docs = corpus(&[(2023, 100), (2024, 200), (2025, 300)]);
    let h = harness(FakeUpstream::new(docs, Quirks::default()));
    let out = h.sampler.start(dry(input()), token()).await.unwrap();
    assert!(out.job_id.is_none() && out.state.is_none());
    let p = &out.plan;
    assert_eq!(p.mode, SampleMode::RandomPages);
    assert_eq!(p.total_found, Some(600));
    assert!(!p.total_is_lower_bound);
    // корень + 11 окон
    assert_eq!(h.fake.search_calls(), 12);
    assert_eq!(p.requests_used_for_plan, 24);
    assert_eq!(p.parts_expected, 11);
    assert_eq!(
        (p.n, p.seed, p.budget, p.daily_remaining),
        (50, 1, 300, 3000)
    );
    // квоты 8/17/25 → страниц 4 + 9 + 13 = 26, первая страница части — из разведки
    let min = 24 + 2 * (26 - 3) + 50;
    let max = 24 + 2 * 26 + 50;
    assert!(
        (min..=max).contains(&p.requests_estimate),
        "{}",
        p.requests_estimate
    );
    assert_eq!(p.minutes_estimate, p.requests_estimate.div_ceil(60));
    assert!(p.fits_budget);

    // повторный план берёт разведку из памяти
    let again = h.sampler.start(dry(input()), token()).await.unwrap();
    assert_eq!(h.fake.search_calls(), 12);
    assert_eq!(again.plan.requests_used_for_plan, 0);
    assert_eq!(again.plan.requests_estimate, p.requests_estimate);

    // запуск после плана: разведка не повторяется, страницы разведки — в задании
    let (start, st) = run(&h.sampler, input()).await;
    assert_eq!(start.plan.requests_estimate, p.requests_estimate);
    assert_eq!(st.state, JobState::Done);
    let report = st.report.unwrap();
    assert_eq!(report.selected_sum, 50);
    let quotas: Vec<(String, u32)> = report
        .parts
        .iter()
        .filter(|pt| pt.quota > 0)
        .map(|pt| (pt.label.clone(), pt.quota))
        .collect();
    assert_eq!(
        quotas,
        vec![("2023".into(), 8), ("2024".into(), 17), ("2025".into(), 25)]
    );
    // страницы отбора без первых: ровно столько, сколько в оценке
    let sample_pages = (p.requests_estimate - 24 - 50) / 2;
    assert_eq!(h.fake.search_calls(), 12 + sample_pages as usize);
    assert_eq!(report.requests_used, sample_pages * 2 + 50);
    assert_eq!(h.fake.decision_calls(), 50);
}

#[tokio::test]
async fn auto_single_part_up_to_500() {
    let h = harness(FakeUpstream::new(corpus(&[(2025, 300)]), Quirks::default()));
    let out = h.sampler.start(dry(input()), token()).await.unwrap();
    assert_eq!(out.plan.parts_expected, 1);
    assert_eq!(h.fake.search_calls(), 1);
    // 25 страниц из 30, по два акта
    let (_, st) = run(&h.sampler, input()).await;
    let r = st.report.unwrap();
    assert_eq!(r.parts.len(), 1);
    let part = &r.parts[0];
    assert_eq!(part.label, "весь запрос");
    assert_eq!(part.found, Some(300));
    assert_eq!(part.pages_reachable, 30);
    assert_eq!(part.pages_fetched, 25);
    assert_eq!(part.selected, 50);
    assert!(!part.truncated && !part.incomplete);
    // π = (25/30)·(2/10) → вес 6, Σw = 300
    assert!((part.weight.unwrap() - 6.0).abs() < 1e-9);
    let rows = all_rows(&h.sampler, &st.job_id).await;
    let sum: f64 = rows.iter().map(|r| r.weight).sum();
    assert!((sum - 300.0).abs() < 1e-6);
    assert_eq!(r.coverage, Some(250.0 / 300.0));
    assert!(r.caveats[0].contains("Оценочная статистика по доступной выборке, не генеральная."));
    assert!(r.caveats.iter().any(|c| c.contains("2026-12-01")));
    assert!(r.caveats.iter().any(|c| c.contains("оценка")));
    assert!(r.weight_formula.contains("π = (k/P)·(m/c)"));
    assert!(r.weight_formula.contains("Σw·x / Σw"));
}

#[tokio::test]
async fn date_windows_split_until_500() {
    let docs = corpus(&[(2024, 100), (2025, 1800)]);
    let h = harness(FakeUpstream::new(docs, Quirks::default()));
    let (_, st) = run(&h.sampler, input()).await;
    let r = st.report.unwrap();
    // 2025 → полугодия (~900) → кварталы (~450)
    let labels: Vec<&str> = r.parts.iter().map(|p| p.label.as_str()).collect();
    assert!(!labels.contains(&"2025"), "{labels:?}");
    assert_eq!(labels.iter().filter(|l| l.starts_with("2025-")).count(), 4);
    assert!(r.parts.iter().all(|p| p.found.unwrap() <= 500));
    assert!(r.parts.iter().all(|p| !p.truncated && !p.incomplete));
    assert!(r.unallocated.is_empty());
    assert!(r.date_filter_suspect.is_empty());
    assert_eq!(r.found_exact_sum, 1900);
    assert_eq!(r.selected_sum, 50);
    // суммы по частям сходятся с найденным
    let found: u64 = r.parts.iter().filter_map(|p| p.found).sum();
    assert_eq!(found, 1900);
}

#[tokio::test]
async fn unallocated_when_children_do_not_sum() {
    let h2025 = year(2025).halves().unwrap();
    let q = Quirks {
        count_delta: vec![(h2025.0, 7)],
        ..Quirks::default()
    };
    let docs = corpus(&[(2024, 100), (2025, 1800)]);
    let h = harness(FakeUpstream::new(docs, q));
    let mut i = input();
    i.with_texts = Some(false);
    let (_, st) = run(&h.sampler, i).await;
    let r = st.report.unwrap();
    let u = r
        .unallocated
        .iter()
        .find(|u| u.parent == "2025")
        .expect("сверка 2025 года");
    assert_eq!(u.parent_found, 1800);
    assert_eq!(u.children_found, 1807);
    assert_eq!(u.difference, -7);
    // первое полугодие заявило 910, а его кварталы дают 903
    let label = h2025.0.label();
    let u = r.unallocated.iter().find(|u| u.parent == label).unwrap();
    assert_eq!(u.difference, 7);
    assert!(r.caveats.iter().any(|c| c.contains("unallocated")));
    // корень сходится с окнами
    assert!(!r.unallocated.iter().any(|u| u.parent == "весь запрос"));
}

#[tokio::test]
async fn window_covering_everything_is_not_suspect() {
    // Д9: всё найденное — в одном году; окно 2025 равно корню, но соседи пусты
    let h = harness(FakeUpstream::new(corpus(&[(2025, 800)]), Quirks::default()));
    let mut i = input();
    i.with_texts = Some(false);
    let (_, st) = run(&h.sampler, i).await;
    let r = st.report.unwrap();
    assert!(
        r.date_filter_suspect.is_empty(),
        "{:?}",
        r.date_filter_suspect
    );
    assert!(r.parts.iter().all(|p| !p.date_filter_suspect));
    assert_eq!(r.selected_sum, 50);
    assert_eq!(r.found_exact_sum, 800);
}

#[tokio::test]
async fn ignored_date_filter_is_detected_and_excluded() {
    let q = Quirks {
        ignore_dates: vec![year(2024)],
        ..Quirks::default()
    };
    let docs = corpus(&[(2023, 300), (2024, 300), (2025, 300)]);
    let h = harness(FakeUpstream::new(docs, q));
    let plan = h.sampler.start(dry(input()), token()).await.unwrap();
    assert!(plan.notes.iter().any(|n| n.contains("сбой фильтра дат")));
    let mut i = input();
    i.with_texts = Some(false);
    let (_, st) = run(&h.sampler, i).await;
    let r = st.report.unwrap();
    assert_eq!(r.date_filter_suspect, vec!["2024".to_string()]);
    let p2024 = r.parts.iter().find(|p| p.label == "2024").unwrap();
    assert!(p2024.date_filter_suspect);
    assert_eq!((p2024.quota, p2024.selected), (0, 0));
    // окно, выдавшее весь корпус, не дробится и не входит в суммы
    assert_eq!(p2024.found, Some(900));
    assert_eq!(r.found_exact_sum, 600);
    let quotas: Vec<u32> = ["2023", "2025"]
        .iter()
        .map(|l| r.parts.iter().find(|p| p.label == *l).unwrap().quota)
        .collect();
    assert_eq!(quotas, vec![25, 25]);
    assert!(r.caveats.iter().any(|c| c.contains("сбой фильтра дат")));
    let rows = all_rows(&h.sampler, &st.job_id).await;
    assert!(rows.iter().all(|r| r.part != "2024"));
}

#[tokio::test]
async fn window_with_whole_corpus_survives_broken_sibling() {
    // Д9: весь корпус — 2025 год (900 актов); окно «ранее» сайт отдаёт без
    // фильтра дат: 900 и та же первая страница. Сбойное — только «ранее»
    // (даты его карточек на годы позже окна); 2025 законно содержит всё.
    let earlier = sudact_mcp::domain::dates::DateWindow::new(
        chrono::NaiveDate::from_ymd_opt(1990, 1, 1).unwrap(),
        chrono::NaiveDate::from_ymd_opt(2016, 12, 31).unwrap(),
    )
    .unwrap();
    let q = Quirks {
        ignore_dates: vec![earlier],
        ..Quirks::default()
    };
    let h = harness(FakeUpstream::new(corpus(&[(2025, 900)]), q));
    let mut i = input();
    i.with_texts = Some(false);
    let (_, st) = run(&h.sampler, i).await;
    let r = st.report.unwrap();
    assert_eq!(r.date_filter_suspect, vec![earlier.label()]);
    assert_eq!(r.found_exact_sum, 900);
    assert_eq!(r.selected_sum, 50);
    // 2025 (900 > 500) раздроблен на полугодия, все строки — из них
    let rows = all_rows(&h.sampler, &st.job_id).await;
    assert_eq!(rows.len(), 50);
    assert!(
        rows.iter().all(|row| row.part.starts_with("2025-")),
        "{rows:?}"
    );
    assert!(
        r.parts
            .iter()
            .all(|p| p.label == earlier.label() || !p.date_filter_suspect)
    );
}

#[tokio::test]
async fn truncated_and_lower_bound_parts() {
    // 2000 актов за 20 дней: окна до месяца всё равно больше 500
    let from = chrono::NaiveDate::from_ymd_opt(2025, 3, 1).unwrap();
    let to = chrono::NaiveDate::from_ymd_opt(2025, 3, 20).unwrap();
    let q = Quirks {
        lower_bound_above: Some(900),
        ..Quirks::default()
    };
    let h = harness(FakeUpstream::new(spread(from, to, 2000, 1), q));
    let plan = h.sampler.start(dry(input()), token()).await.unwrap();
    assert!(plan.plan.total_is_lower_bound);
    assert_eq!(plan.plan.total_found, Some(900));
    let mut i = input();
    i.with_texts = Some(false);
    let (_, st) = run(&h.sampler, i).await;
    let r = st.report.unwrap();
    let big: Vec<&PartReport> = r
        .parts
        .iter()
        .filter(|p| p.found.unwrap_or(0) > 0)
        .collect();
    assert_eq!(big.len(), 2, "{:?}", r.parts);
    for p in &big {
        assert!(p.truncated);
        assert!(p.found_is_lower_bound);
        assert_eq!(p.pages_reachable, 50);
        assert!(p.notes.iter().any(|n| n.contains("дробить дальше некуда")));
    }
    assert_eq!(r.parts_lower_bound, 2);
    // нижние границы не входят в охват и в сумму точных чисел
    assert_eq!(r.found_exact_sum, 0);
    assert_eq!(r.coverage, None);
    assert!(r.caveats.iter().any(|c| c.contains("Усечены части")));
    assert!(r.caveats.iter().any(|c| c.contains("нижней границей")));
    assert!(r.weight_formula.contains("достижимым"));
    // вес относится к достижимым 500 актам каждой части
    let rows = all_rows(&h.sampler, &st.job_id).await;
    for p in &big {
        let sum: f64 = rows
            .iter()
            .filter(|row| row.part == p.label)
            .map(|row| row.weight)
            .sum();
        assert!((sum - 500.0).abs() < 1e-6, "{sum}");
    }
}

#[tokio::test]
async fn empty_result_creates_no_job() {
    let h = harness(FakeUpstream::new(Vec::new(), Quirks::default()));
    let plan = h.sampler.start(dry(input()), token()).await.unwrap();
    assert_eq!(plan.plan.total_found, Some(0));
    assert_eq!(plan.plan.parts_expected, 0);
    assert!(plan.notes.iter().any(|n| n.contains("выборка пуста")));
    let out = h.sampler.start(input(), token()).await.unwrap();
    assert!(out.job_id.is_none());
    assert!(out.notes.iter().any(|n| n.contains("выборка пуста")));
    assert!(h.sampler.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn estimate_over_budget() {
    let docs = corpus(&[(2023, 300), (2024, 300), (2025, 300)]);
    let h = harness(FakeUpstream::new(docs, Quirks::default()));
    let mut i = input();
    i.n = Some(200);
    let plan = h.sampler.start(dry(i.clone()), token()).await.unwrap();
    assert!(!plan.plan.fits_budget);
    assert!(plan.plan.requests_estimate > 300);
    let e = h.sampler.start(i.clone(), token()).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::BudgetExceeded);
    assert!(e.action.unwrap().contains("random_pages"));
    // max_requests только уменьшает бюджет
    let mut j = input();
    j.max_requests = Some(10_000);
    let p = h.sampler.start(dry(j), token()).await.unwrap();
    assert_eq!(p.plan.budget, 300);
    // режимы с полным листанием требуют большого бюджета
    let mut k = input();
    k.mode = Some(SampleMode::Stratified);
    let p = h.sampler.start(dry(k), token()).await.unwrap();
    assert_eq!(p.plan.mode, SampleMode::Stratified);
    // разведка 12 страниц + листание по 29 страниц трёх окон + 50 текстов
    assert_eq!(p.plan.requests_estimate, 24 + 2 * 87 + 50);
}

#[tokio::test]
async fn daily_remaining_bounds_budget() {
    let clock = TestClock::new(t0());
    let store = open_store(None, &clock);
    let fake = std::sync::Arc::new(FakeUpstream::new(corpus(&[(2025, 300)]), Quirks::default()));
    let s = sampler_on(store, fake, SamplerConfig::default(), &clock, 40);
    let p = s.start(dry(input()), token()).await.unwrap();
    assert_eq!(p.plan.budget, 40);
    assert!(!p.plan.fits_budget);
    assert!(p.notes.iter().any(|n| n.contains("суточным потолком")));
    let s0 = sampler_on(
        open_store(None, &clock),
        std::sync::Arc::new(FakeUpstream::new(corpus(&[(2025, 300)]), Quirks::default())),
        SamplerConfig::default(),
        &clock,
        0,
    );
    let e = s0.start(input(), token()).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::BudgetExceeded);
}

#[tokio::test]
async fn by_region_cascade_uses_all_instances() {
    // ВС: только даты; общая юрисдикция с регионом: инстанции (все пять) → годы
    let docs = corpus(&[(2024, 400), (2025, 400)]);
    let cfg = SamplerConfig {
        job_max_requests: 5000,
        ..SamplerConfig::default()
    };
    let h = harness_with(FakeUpstream::new(docs, Quirks::default()), cfg);
    let mut i = input();
    i.mode = Some(SampleMode::ByRegion);
    i.area = Some("Москва".into());
    i.with_texts = Some(false);
    i.n = Some(10);
    let out = h.sampler.start(dry(i.clone()), token()).await.unwrap();
    assert_eq!(out.plan.mode, SampleMode::ByRegion);
    // подделка не различает инстанции: каждая из пяти видит 800 > 500 и дробится по годам
    let (_, st) = run(&h.sampler, i).await;
    let r = st.report.unwrap();
    let instances: std::collections::BTreeSet<String> = r
        .parts
        .iter()
        .filter_map(|p| p.label.split(" / ").next().map(str::to_string))
        .collect();
    assert_eq!(instances.len(), 5, "{instances:?}");
    assert!(r.weight_formula.contains("N_h / n_h"));
    assert_eq!(r.selected_sum, 10);
    // по одному отбору на часть — вес N_h / n_h
    for p in r.parts.iter().filter(|p| p.selected > 0) {
        let w = p.found.unwrap() as f64 / p.selected as f64;
        assert!((p.weight.unwrap() - w).abs() < 1e-9);
    }
}

/// После блокировки первый запрос — проба, и второму окну отказывают, не
/// спрашивая сайт. План дожидается пробы и повторяет окно, а не отвечает
/// «sudact ограничил доступ» при исправном сайте.
#[tokio::test]
async fn refusal_during_the_probe_does_not_stop_the_plan() {
    let docs = corpus(&[(2022, 450), (2023, 450), (2024, 450)]);
    let plan = |quirks: Quirks| {
        let h = harness(FakeUpstream::new(docs.clone(), quirks));
        async move {
            let out = h.sampler.start(dry(input()), token()).await.unwrap();
            (out.plan, h.fake.search_calls())
        }
    };
    let slow = Quirks {
        search_delay: Some(std::time::Duration::from_millis(20)),
        ..Quirks::default()
    };
    let (usual, calls) = plan(slow.clone()).await;
    let (probed, probed_calls) = plan(Quirks {
        probe_after: Some(1),
        ..slow
    })
    .await;
    assert_eq!(probed_calls, calls + 1, "повторено одно окно");
    assert_eq!(
        serde_json::to_value(&probed).unwrap(),
        serde_json::to_value(&usual).unwrap()
    );
}
