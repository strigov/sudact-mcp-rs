//! Справочник судов: учёт встреч, поиск без учёта регистра, «ё», фильтр раздела.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use sudact_mcp::domain::{EntityId, Section};
use sudact_mcp::store::{Clock, CourtEntry, CourtSighting, Store, StoreConfig, db_time};

const SPB_MOSCOW_DISTRICT: &str = "Московский районный суд (Город Санкт-Петербург)";
const NIKULINSKY: &str = "Никулинский районный суд (Город Москва)";
const KOROLEV: &str = "Королёвский городской суд (Московская область)";
const BEREZOVSKY: &str = "Березовский районный суд (Свердловская область)";

fn mem_store() -> Store {
    Store::open(None, StoreConfig::default()).unwrap()
}

fn sight(name: &str) -> CourtSighting {
    CourtSighting::new(name, None)
}

fn names(entries: &[CourtEntry]) -> Vec<&str> {
    entries.iter().map(|e| e.name.as_str()).collect()
}

async fn seed(store: &Store) {
    store
        .record_courts(
            Section::Regular,
            vec![
                sight(SPB_MOSCOW_DISTRICT),
                sight(NIKULINSKY),
                sight(NIKULINSKY),
                sight(KOROLEV),
                sight(BEREZOVSKY),
            ],
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn each_sighting_increments_seen() {
    let store = mem_store();
    seed(&store).await;
    let found = store
        .find_courts(Some(Section::Regular), "никулинский", 10)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].seen, 2);
    assert_eq!(found[0].section, Section::Regular);
    assert_eq!(found[0].court_id, None);

    store
        .record_courts(Section::Regular, vec![sight(NIKULINSKY)])
        .await
        .unwrap();
    let found = store
        .find_courts(Some(Section::Regular), "никулинский", 10)
        .await
        .unwrap();
    assert_eq!(found[0].seen, 3);
    assert_eq!(store.stats().await.unwrap().courts, 4);
}

#[tokio::test]
async fn court_id_is_set_when_it_becomes_known() {
    let store = mem_store();
    let id = EntityId::parse("I2RANpIcphUR").unwrap();
    store
        .record_courts(Section::Regular, vec![sight(NIKULINSKY)])
        .await
        .unwrap();
    store
        .record_courts(
            Section::Regular,
            vec![CourtSighting::new(NIKULINSKY, Some(id.clone()))],
        )
        .await
        .unwrap();
    let found = store.find_courts(None, "никулинский", 10).await.unwrap();
    assert_eq!(found[0].court_id, Some(id.clone()));

    // встреча без идентификатора не стирает известный
    store
        .record_courts(Section::Regular, vec![sight(NIKULINSKY)])
        .await
        .unwrap();
    let found = store.find_courts(None, "никулинский", 10).await.unwrap();
    assert_eq!(found[0].court_id, Some(id));
    assert_eq!(found[0].seen, 3);
}

#[tokio::test]
async fn search_is_unicode_case_insensitive() {
    let store = mem_store();
    seed(&store).await;
    for q in [
        "московский",
        "МОСКОВСКИЙ",
        "МоСкОвСкИй районный",
        "санкт-петербург",
        "московский петербург",
        "(город санкт-петербург)",
        "  московский   суд  ",
    ] {
        let found = store.find_courts(None, q, 10).await.unwrap();
        assert!(
            names(&found).contains(&SPB_MOSCOW_DISTRICT),
            "запрос {q:?} не нашёл суд: {found:?}"
        );
    }
    // каждое слово обязано входить в название
    let found = store
        .find_courts(None, "московский казань", 10)
        .await
        .unwrap();
    assert!(found.is_empty(), "{found:?}");
}

#[tokio::test]
async fn substring_match_finds_several_courts() {
    let store = mem_store();
    seed(&store).await;
    // «моск» входит и в «Московский», и в «Москва», и в «Московская»
    let found = store.find_courts(None, "моск", 10).await.unwrap();
    let mut got = names(&found);
    got.sort_unstable();
    let mut want = vec![SPB_MOSCOW_DISTRICT, NIKULINSKY, KOROLEV];
    want.sort_unstable();
    assert_eq!(got, want);
}

#[tokio::test]
async fn yo_and_ye_are_equal() {
    let store = mem_store();
    seed(&store).await;
    // название с «ё», запрос с «е» и наоборот
    for q in ["королевский", "королёвский", "КОРОЛЁВСКИЙ"] {
        let found = store.find_courts(None, q, 10).await.unwrap();
        assert_eq!(names(&found), vec![KOROLEV], "запрос {q:?}");
    }
    for q in ["березовский", "берёзовский", "БЕРЁЗОВСКИЙ"] {
        let found = store.find_courts(None, q, 10).await.unwrap();
        assert_eq!(names(&found), vec![BEREZOVSKY], "запрос {q:?}");
    }
    // название хранится как на сайте, с «ё»
    let found = store.find_courts(None, "королевский", 1).await.unwrap();
    assert_eq!(found[0].name, KOROLEV);
}

#[tokio::test]
async fn section_filter() {
    let store = mem_store();
    let name = "Судебный участок № 1 Никулинского района (Город Москва)";
    store
        .record_courts(Section::Magistrate, vec![sight(name)])
        .await
        .unwrap();
    store
        .record_courts(Section::Regular, vec![sight(name), sight(name)])
        .await
        .unwrap();
    store
        .record_courts(
            Section::Arbitral,
            vec![sight("Арбитражный суд города Москвы")],
        )
        .await
        .unwrap();

    let all = store.find_courts(None, "участок", 10).await.unwrap();
    assert_eq!(all.len(), 2);
    // сначала чаще встреченный
    assert_eq!(all[0].section, Section::Regular);
    assert_eq!(all[0].seen, 2);
    assert_eq!(all[1].section, Section::Magistrate);

    let mag = store
        .find_courts(Some(Section::Magistrate), "участок", 10)
        .await
        .unwrap();
    assert_eq!(mag.len(), 1);
    assert_eq!(mag[0].section, Section::Magistrate);
    assert_eq!(mag[0].seen, 1);

    let none = store
        .find_courts(Some(Section::Vsrf), "участок", 10)
        .await
        .unwrap();
    assert!(none.is_empty());

    let arb = store
        .find_courts(Some(Section::Arbitral), "москвы", 10)
        .await
        .unwrap();
    assert_eq!(names(&arb), vec!["Арбитражный суд города Москвы"]);
}

#[tokio::test]
async fn ordering_by_seen_then_name_and_limit() {
    let store = mem_store();
    store
        .record_courts(
            Section::Regular,
            vec![
                sight("Б районный суд"),
                sight("А районный суд"),
                sight("В районный суд"),
                sight("В районный суд"),
                sight("В районный суд"),
                sight("Г районный суд"),
                sight("Г районный суд"),
            ],
        )
        .await
        .unwrap();
    let found = store.find_courts(None, "районный", 10).await.unwrap();
    assert_eq!(
        names(&found),
        vec![
            "В районный суд",
            "Г районный суд",
            "А районный суд",
            "Б районный суд"
        ]
    );
    let top = store.find_courts(None, "районный", 2).await.unwrap();
    assert_eq!(names(&top), vec!["В районный суд", "Г районный суд"]);
    assert!(
        store
            .find_courts(None, "районный", 0)
            .await
            .unwrap()
            .is_empty()
    );

    // пустой запрос — самые частые суды
    let top = store.find_courts(None, "   ", 1).await.unwrap();
    assert_eq!(names(&top), vec!["В районный суд"]);
}

#[tokio::test]
async fn names_are_cleaned_and_junk_is_skipped() {
    let store = mem_store();
    store
        .record_courts(
            Section::Regular,
            vec![
                sight("  Никулинский   районный суд\n(Город Москва) "),
                sight(NIKULINSKY),
                sight(""),
                sight("   "),
                sight("—"),
                sight(&"суд ".repeat(200)),
            ],
        )
        .await
        .unwrap();
    let found = store.find_courts(None, "", 10).await.unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].name, NIKULINSKY);
    assert_eq!(found[0].seen, 2);
}

#[tokio::test]
async fn like_wildcards_are_literal() {
    let store = mem_store();
    seed(&store).await;
    // знаки LIKE не работают как шаблоны: «%» и «_» — просто разделители
    let found = store.find_courts(None, "%", 10).await.unwrap();
    assert_eq!(found.len(), 4);
    let found = store.find_courts(None, "суд_районный", 10).await.unwrap();
    let mut got = names(&found);
    got.sort_unstable();
    let mut want = vec![SPB_MOSCOW_DISTRICT, NIKULINSKY, BEREZOVSKY];
    want.sort_unstable();
    assert_eq!(got, want);
}

#[tokio::test]
async fn sighting_times_are_not_stored() {
    // Время встречи связало бы суд с моментом поиска (architecture.md, 7, 12.3):
    // в справочнике только раздел, название, идентификатор и число встреч.
    let t0 = Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap();
    let cell = Arc::new(AtomicI64::new(t0.timestamp_millis()));
    let clock: Clock = {
        let cell = Arc::clone(&cell);
        Arc::new(move || DateTime::from_timestamp_millis(cell.load(Ordering::SeqCst)).unwrap())
    };
    let store = Store::open_with_clock(None, StoreConfig::default(), clock).unwrap();
    store
        .record_courts(Section::Regular, vec![sight(NIKULINSKY)])
        .await
        .unwrap();
    let hour = i64::try_from(Duration::from_secs(3600).as_millis()).unwrap();
    cell.fetch_add(hour, Ordering::SeqCst);
    store
        .record_courts(Section::Regular, vec![sight(NIKULINSKY)])
        .await
        .unwrap();

    let row: Vec<String> = store
        .call(|conn| {
            Ok(conn.query_row("SELECT * FROM courts", [], |r| {
                (0..r.as_ref().column_count())
                    .map(|i| {
                        r.get::<_, rusqlite::types::Value>(i)
                            .map(|v| format!("{v:?}"))
                    })
                    .collect()
            })?)
        })
        .await
        .unwrap();
    assert_eq!(row.len(), 5, "{row:?}");
    let seconds = |ms: i64| (ms / 1000).to_string();
    for t in [db_time(t0), db_time(t0) + hour] {
        assert!(
            row.iter().all(|v| !v.contains(&seconds(t))),
            "время встречи в справочнике: {row:?}"
        );
    }
    let found = store.find_courts(None, "никулинский", 10).await.unwrap();
    assert_eq!(found[0].seen, 2, "число встреч остаётся");
}

#[tokio::test]
async fn courts_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sudact.db");
    {
        let store = Store::open(Some(&path), StoreConfig::default()).unwrap();
        seed(&store).await;
    }
    let store = Store::open(Some(&path), StoreConfig::default()).unwrap();
    let found = store.find_courts(None, "никулинский", 10).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].seen, 2);
}

#[test]
fn court_entry_serializes_for_tools() {
    let e = CourtEntry {
        section: Section::Regular,
        name: NIKULINSKY.to_string(),
        court_id: EntityId::parse("I2RANpIcphUR"),
        seen: 5,
    };
    let v = serde_json::to_value(&e).unwrap();
    assert_eq!(v["section"], "regular");
    assert_eq!(v["court_id"], "I2RANpIcphUR");
    assert_eq!(v["seen"], 5);
    let schema = serde_json::to_value(schemars::schema_for!(CourtEntry)).unwrap();
    assert!(schema["properties"]["name"].is_object());
}
