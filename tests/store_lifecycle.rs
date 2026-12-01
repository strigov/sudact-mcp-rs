//! Открытие и миграции, служебные значения, обработчики очистки, `call`,
//! одновременные вызовы, периодическое обслуживание.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use sudact_mcp::domain::{DocId, DocRef, Section};
use sudact_mcp::store::schema::{SCHEMA_VERSION, SCHEMA_VERSION_KEY};
use sudact_mcp::store::{
    CleanupHook, Clock, CourtSighting, Store, StoreConfig, StoreStats, db_time, from_db_time,
};

fn doc(id: &str) -> DocRef {
    DocRef::new(Section::Regular, DocId::parse(id).unwrap())
}

fn fixed_clock(t: DateTime<Utc>) -> (Arc<AtomicI64>, Clock) {
    let cell = Arc::new(AtomicI64::new(t.timestamp_millis()));
    let c = Arc::clone(&cell);
    let clock: Clock =
        Arc::new(move || DateTime::from_timestamp_millis(c.load(Ordering::SeqCst)).unwrap());
    (cell, clock)
}

fn table_columns(conn: &rusqlite::Connection, table: &str) -> anyhow::Result<Vec<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(cols)
}

#[test]
fn default_config() {
    let cfg = StoreConfig::default();
    assert_eq!(cfg.doc_ttl, Duration::from_secs(30 * 24 * 3600));
    assert_eq!(cfg.doc_cache_max_bytes, 512 * 1024 * 1024);
    assert!(cfg.doc_cache_enabled);
    assert_eq!(cfg.job_retention, Duration::from_secs(24 * 3600));
}

#[test]
fn db_time_roundtrip() {
    let t = Utc.with_ymd_and_hms(2026, 12, 1, 10, 30, 15).unwrap();
    assert_eq!(from_db_time(db_time(t)), t);
    assert_eq!(from_db_time(i64::MAX), DateTime::UNIX_EPOCH);
}

#[test]
fn store_is_shareable() {
    fn assert_send_sync<T: Send + Sync + Clone + 'static>() {}
    assert_send_sync::<Store>();
    let store = Store::open(None, StoreConfig::default()).unwrap();
    let dbg = format!("{store:?}");
    assert!(dbg.contains("Store"));
}

#[tokio::test]
async fn in_memory_stats() {
    let store = Store::open(None, StoreConfig::default()).unwrap();
    let stats = store.stats().await.unwrap();
    assert_eq!(
        stats,
        StoreStats {
            documents: 0,
            documents_bytes: 0,
            courts: 0,
            schema_version: SCHEMA_VERSION,
            path: None,
            doc_cache_enabled: true,
        }
    );
    let json = serde_json::to_value(&stats).unwrap();
    assert_eq!(json["schema_version"], SCHEMA_VERSION);
    assert!(json["path"].is_null());
    let schema = serde_json::to_value(schemars::schema_for!(StoreStats)).unwrap();
    assert!(schema["properties"]["documents_bytes"].is_object());
}

#[tokio::test]
async fn file_store_creates_dirs_and_sets_pragmas() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data").join("nested").join("sudact.db");
    let store = Store::open(Some(&path), StoreConfig::default()).unwrap();
    assert!(path.exists());

    let (mode, fk, sync, busy, secure): (String, i64, i64, i64, i64) = store
        .call(|conn| {
            let mode = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
            let fk = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
            let sync = conn.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
            let busy = conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
            let secure = conn.query_row("PRAGMA secure_delete", [], |r| r.get(0))?;
            Ok((mode, fk, sync, busy, secure))
        })
        .await
        .unwrap();
    assert_eq!(mode.to_lowercase(), "wal");
    assert_eq!(fk, 1);
    assert_eq!(sync, 1, "synchronous = NORMAL");
    assert_eq!(busy, 5000);
    assert_eq!(secure, 1, "secure_delete = ON: удалённое затирается");

    let stats = store.stats().await.unwrap();
    assert_eq!(
        stats.path.as_deref(),
        Some(path.display().to_string().as_str())
    );
}

#[tokio::test]
async fn reopen_is_idempotent_and_keeps_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sudact.db");
    {
        let store = Store::open(Some(&path), StoreConfig::default()).unwrap();
        store
            .put_document(&doc("T13cdsfA411P"), "<p>акт</p>", 1)
            .await
            .unwrap();
        store
            .record_courts(
                Section::Regular,
                vec![CourtSighting::new(
                    "Никулинский районный суд (Город Москва)",
                    None,
                )],
            )
            .await
            .unwrap();
        store
            .set_meta("dicts_built_at", "2026-12-01")
            .await
            .unwrap();
    }
    for _ in 0..2 {
        let store = Store::open(Some(&path), StoreConfig::default()).unwrap();
        let stats = store.stats().await.unwrap();
        assert_eq!(stats.schema_version, SCHEMA_VERSION);
        assert_eq!(stats.documents, 1);
        assert_eq!(stats.courts, 1);
        assert_eq!(
            store.get_meta("dicts_built_at").await.unwrap().as_deref(),
            Some("2026-12-01")
        );
        assert_eq!(
            store.get_meta(SCHEMA_VERSION_KEY).await.unwrap(),
            Some(SCHEMA_VERSION.to_string())
        );
        let rows: i64 = store
            .call(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM meta WHERE key = 'schema_version'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(rows, 1);
    }
}

#[tokio::test]
async fn two_handles_on_one_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sudact.db");
    let a = Store::open(Some(&path), StoreConfig::default()).unwrap();
    let b = Store::open(Some(&path), StoreConfig::default()).unwrap();
    a.put_document(&doc("FromHandleA"), "<p>а</p>", 1)
        .await
        .unwrap();
    b.put_document(&doc("FromHandleB"), "<p>б</p>", 1)
        .await
        .unwrap();
    assert!(b.get_document(&doc("FromHandleA")).await.unwrap().is_some());
    assert!(a.get_document(&doc("FromHandleB")).await.unwrap().is_some());
}

#[tokio::test]
async fn newer_schema_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sudact.db");
    {
        let store = Store::open(Some(&path), StoreConfig::default()).unwrap();
        store
            .call(|conn| {
                conn.execute(
                    "UPDATE meta SET value = '999' WHERE key = 'schema_version'",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }
    let err = Store::open(Some(&path), StoreConfig::default()).unwrap_err();
    assert!(format!("{err:#}").contains("новее"), "{err:#}");
}

#[tokio::test]
async fn schema_has_no_query_columns() {
    let store = Store::open(None, StoreConfig::default()).unwrap();
    let (docs, courts, meta) = store
        .call(|conn| {
            Ok((
                table_columns(conn, "documents")?,
                table_columns(conn, "courts")?,
                table_columns(conn, "meta")?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(
        docs,
        [
            "section",
            "doc_id",
            "size",
            "parser_version",
            "fetched_at",
            "html_z"
        ]
    );
    // Ни времени встреч, ни чего-либо ещё, что связало бы суд с моментом поиска.
    assert_eq!(courts, ["section", "name", "name_norm", "court_id", "seen"]);
    assert_eq!(meta, ["key", "value"]);
}

#[tokio::test]
async fn meta_get_set() {
    let store = Store::open(None, StoreConfig::default()).unwrap();
    assert_eq!(store.get_meta("search_path").await.unwrap(), None);
    store.set_meta("search_path", "ajax").await.unwrap();
    assert_eq!(
        store.get_meta("search_path").await.unwrap().as_deref(),
        Some("ajax")
    );
    store.set_meta("search_path", "sync").await.unwrap();
    assert_eq!(
        store.get_meta("search_path").await.unwrap().as_deref(),
        Some("sync")
    );
    // версию схемы меняют только миграции
    assert!(store.set_meta(SCHEMA_VERSION_KEY, "0").await.is_err());
    assert_eq!(store.stats().await.unwrap().schema_version, SCHEMA_VERSION);
}

#[tokio::test]
async fn cleanup_hooks_run_on_evict() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 2, 8, 0, 0).unwrap();
    let (_cell, clock) = fixed_clock(t0);
    let store = Store::open_with_clock(None, StoreConfig::default(), clock).unwrap();

    // имитация таблицы заданий: завершённые раньше срока удаляются обработчиком
    store
        .call(|conn| {
            conn.execute_batch(
                "CREATE TABLE fake_jobs (id INTEGER PRIMARY KEY, finished_at INTEGER);
                 INSERT INTO fake_jobs (finished_at) VALUES (1), (2), (NULL);",
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let seen_now = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&seen_now);
    let jobs_hook: CleanupHook = Arc::new(move |conn, now| {
        *seen.lock().unwrap() = Some(now);
        let n = conn.execute(
            "DELETE FROM fake_jobs WHERE finished_at IS NOT NULL AND finished_at < ?1",
            [db_time(now)],
        )?;
        Ok(n as u64)
    });
    let failing: CleanupHook = Arc::new(|_, _| anyhow::bail!("сбой обработчика"));
    let calls = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&calls);
    let counting: CleanupHook = Arc::new(move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(0)
    });
    store.add_cleanup_hook(jobs_hook);
    store.add_cleanup_hook(failing);
    // обработчик после упавшего всё равно вызывается
    store.add_cleanup_hook(counting);

    let stats = store.evict_expired().await.unwrap();
    assert_eq!(stats.documents, 0);
    assert_eq!(stats.hook_rows, 2);
    assert_eq!(stats.hook_failures, 1);
    assert_eq!(*seen_now.lock().unwrap(), Some(t0));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let left: i64 = store
        .call(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM fake_jobs", [], |r| r.get(0))?))
        .await
        .unwrap();
    assert_eq!(left, 1);

    let stats = store.evict_expired().await.unwrap();
    assert_eq!(stats.hook_rows, 0);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn hooks_are_shared_between_clones() {
    let store = Store::open(None, StoreConfig::default()).unwrap();
    let clone = store.clone();
    clone.add_cleanup_hook(Arc::new(|_, _| Ok(7)));
    assert_eq!(store.evict_expired().await.unwrap().hook_rows, 7);
}

#[tokio::test]
async fn call_propagates_errors_and_survives_panics() {
    let store = Store::open(None, StoreConfig::default()).unwrap();
    let err = store
        .call(|conn| {
            conn.execute("INSERT INTO no_such_table VALUES (1)", [])?;
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no_such_table"), "{err}");

    let err = store
        .call(|conn| -> anyhow::Result<()> {
            let tx = conn.transaction()?;
            tx.execute("INSERT INTO meta (key, value) VALUES ('half', 'done')", [])?;
            panic!("паника внутри операции");
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("прервалась"), "{err}");

    // соединение по-прежнему работает, незавершённая транзакция откатилась
    assert_eq!(store.get_meta("half").await.unwrap(), None);
    store.set_meta("after", "panic").await.unwrap();
    assert_eq!(
        store.get_meta("after").await.unwrap().as_deref(),
        Some("panic")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_concurrent_calls() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(&dir.path().join("sudact.db")), StoreConfig::default()).unwrap();
    let mut tasks = Vec::new();
    for i in 0..64u32 {
        let store = store.clone();
        tasks.push(tokio::spawn(async move {
            let d = doc(&format!("Concurrent{i:04}"));
            let html = format!("<p>Акт № {i}: «решил удовлетворить»</p>").repeat(50);
            store.put_document(&d, &html, i).await.unwrap();
            let got = store.get_document(&d).await.unwrap().unwrap();
            assert_eq!(got.html, html);
            assert_eq!(got.parser_version, i);
            store
                .record_courts(
                    Section::Regular,
                    vec![CourtSighting::new(
                        format!("Районный суд № {}", i % 8),
                        None,
                    )],
                )
                .await
                .unwrap();
            store.find_courts(None, "районный", 5).await.unwrap();
            store.set_meta(&format!("k{i}"), "v").await.unwrap();
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    let stats = store.stats().await.unwrap();
    assert_eq!(stats.documents, 64);
    assert_eq!(stats.courts, 8);
    let found = store.find_courts(None, "районный суд", 100).await.unwrap();
    assert_eq!(found.len(), 8);
    assert!(found.iter().all(|e| e.seen == 8));
}

#[tokio::test]
async fn maintenance_runs_immediately() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
    let (cell, clock) = fixed_clock(t0);
    let store = Store::open_with_clock(None, StoreConfig::default(), clock).unwrap();
    store
        .put_document(&doc("OldDocument1"), "<p>старый</p>", 1)
        .await
        .unwrap();
    let month = i64::try_from(Duration::from_secs(31 * 24 * 3600).as_millis()).unwrap();
    cell.fetch_add(month, Ordering::SeqCst);

    let handle = store.spawn_maintenance(Duration::from_secs(3600));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if store.stats().await.unwrap().documents == 0 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "очистка не выполнилась"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    handle.abort();
    assert!(handle.await.unwrap_err().is_cancelled());
}

/// Сколько раз `needle` встречается в файле (нет файла — ни разу).
fn occurrences(path: &Path, needle: &[u8]) -> usize {
    std::fs::read(path)
        .map(|bytes| bytes.windows(needle.len()).filter(|w| *w == needle).count())
        .unwrap_or(0)
}

fn wal_of(path: &Path) -> PathBuf {
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    PathBuf::from(wal)
}

#[tokio::test]
async fn deleted_rows_leave_no_trace_on_disk() {
    // Удалённые строки (параметры заданий с текстом запроса) не остаются ни в
    // свободных местах файла базы, ни в хвосте журнала WAL.
    const MARKER: &str = "tekst-zaprosa-7f3a9c";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sudact.db");
    let store = Store::open(Some(&path), StoreConfig::default()).unwrap();
    store
        .call(|conn| {
            conn.execute_batch(
                "CREATE TABLE fake_jobs (id INTEGER PRIMARY KEY, params TEXT NOT NULL)",
            )?;
            let tx = conn.transaction()?;
            for i in 0..200 {
                tx.execute(
                    "INSERT INTO fake_jobs (params) VALUES (?1)",
                    [format!("{MARKER}-{i}-{}", "п".repeat(100))],
                )?;
            }
            tx.commit()?;
            // Как после автоматической контрольной точки: строки уже в файле базы.
            conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(occurrences(&path, MARKER.as_bytes()) >= 200);

    store.add_cleanup_hook(Arc::new(|conn, _| {
        Ok(conn.execute("DELETE FROM fake_jobs", [])? as u64)
    }));
    assert_eq!(store.evict_expired().await.unwrap().hook_rows, 200);
    assert_eq!(occurrences(&path, MARKER.as_bytes()), 0, "файл базы");
    assert_eq!(
        occurrences(&wal_of(&path), MARKER.as_bytes()),
        0,
        "журнал WAL"
    );
    drop(store);
    assert_eq!(occurrences(&path, MARKER.as_bytes()), 0);
    assert_eq!(occurrences(&wal_of(&path), MARKER.as_bytes()), 0);
}

#[tokio::test]
async fn disabled_cache_leaves_no_document_bytes_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sudact.db");
    let html = (0..400)
        .map(|i| format!("<p>Абзац {i}: суд решил удовлетворить иск частично.</p>"))
        .collect::<String>();
    let blob: Vec<u8> = {
        let store = Store::open(Some(&path), StoreConfig::default()).unwrap();
        store
            .put_document(&doc("T13cdsfA411P"), &html, 1)
            .await
            .unwrap();
        store
            .call(|conn| {
                conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))?;
                Ok(conn.query_row("SELECT html_z FROM documents", [], |r| r.get(0))?)
            })
            .await
            .unwrap()
    };
    let needle = &blob[16..80];
    assert!(occurrences(&path, needle) >= 1);
    let cfg = StoreConfig {
        doc_cache_enabled: false,
        ..StoreConfig::default()
    };
    let store = Store::open(Some(&path), cfg).unwrap();
    assert_eq!(store.stats().await.unwrap().documents, 0);
    assert_eq!(occurrences(&path, needle), 0, "файл базы");
    assert_eq!(occurrences(&wal_of(&path), needle), 0, "журнал WAL");
}

#[tokio::test]
async fn document_totals_do_not_read_blobs() {
    // Сумма размеров для потолка кэша считается по индексу, а не по строкам
    // со сжатым HTML.
    let store = Store::open(None, StoreConfig::default()).unwrap();
    let plan: Vec<String> = store
        .call(|conn| {
            let mut stmt = conn.prepare(
                "EXPLAIN QUERY PLAN SELECT COUNT(*), COALESCE(SUM(size), 0) FROM documents",
            )?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(3))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap();
    assert!(
        plan.iter()
            .any(|d| d.contains("COVERING INDEX documents_size")),
        "{plan:?}"
    );
}

#[tokio::test]
async fn prerelease_database_is_repaired() {
    // База, созданная прежней редакцией миграции 1 (до выпуска): у справочника
    // судов были столбцы времени встреч, у кэша не было индекса размеров.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sudact.db");
    const FIRST_SEEN: i64 = 1_796_112_345_678;
    {
        let store = Store::open(Some(&path), StoreConfig::default()).unwrap();
        store
            .call(|conn| {
                conn.execute_batch(
                    "DROP TABLE courts;
                     CREATE TABLE courts (
                         section    TEXT    NOT NULL,
                         name       TEXT    NOT NULL,
                         name_norm  TEXT    NOT NULL,
                         court_id   TEXT,
                         seen       INTEGER NOT NULL,
                         first_seen INTEGER NOT NULL,
                         last_seen  INTEGER NOT NULL,
                         PRIMARY KEY (section, name)
                     );
                     DROP INDEX documents_size;",
                )?;
                conn.execute(
                    "INSERT INTO courts VALUES ('regular', 'Никулинский районный суд (Город Москва)',
                     'никулинский районный суд город москва', NULL, 3, ?1, ?1)",
                    [FIRST_SEEN],
                )?;
                conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
                Ok(())
            })
            .await
            .unwrap();
    }
    let stored = &FIRST_SEEN.to_be_bytes()[2..];
    assert!(occurrences(&path, stored) >= 1);

    let store = Store::open(Some(&path), StoreConfig::default()).unwrap();
    let (cols, has_index) = store
        .call(|conn| {
            let has_index: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master
                 WHERE type = 'index' AND name = 'documents_size')",
                [],
                |r| r.get(0),
            )?;
            Ok((table_columns(conn, "courts")?, has_index))
        })
        .await
        .unwrap();
    assert_eq!(cols, ["section", "name", "name_norm", "court_id", "seen"]);
    assert!(has_index);
    assert_eq!(store.stats().await.unwrap().schema_version, SCHEMA_VERSION);
    store
        .record_courts(
            Section::Regular,
            vec![CourtSighting::new(
                "Никулинский районный суд (Город Москва)",
                None,
            )],
        )
        .await
        .unwrap();
    let found = store.find_courts(None, "никулинский", 5).await.unwrap();
    assert_eq!(found[0].seen, 4, "число встреч сохранено");
    drop(store);
    assert_eq!(occurrences(&path, stored), 0, "прежние значения затёрты");
    assert_eq!(occurrences(&wal_of(&path), stored), 0);
}
