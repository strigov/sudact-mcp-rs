//! Схема базы: упорядоченный список миграций, который только дописывается.
//!
//! Правила:
//!
//! - выпущенную миграцию не меняют; новая получает следующий номер и
//!   дописывается в конец [`MIGRATIONS`];
//! - все недостающие миграции применяются при открытии хранилища в одной
//!   транзакции: база либо получает новую схему целиком, либо остаётся прежней;
//! - номер применённой версии хранится в `meta` под ключом
//!   [`SCHEMA_VERSION_KEY`].
//!
//! Таблицы заданий сбора выборки (architecture.md, 9.4) добавляются следующей
//! миграцией в этот же список.

use anyhow::{Context as _, bail};
use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};

/// Ключ `meta`, под которым хранится версия схемы.
pub const SCHEMA_VERSION_KEY: &str = "schema_version";

/// Одна миграция: номер версии и SQL, переводящий схему на эту версию.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    pub version: u32,
    pub sql: &'static str,
}

/// Начальная схема: служебные значения, кэш актов, справочник судов.
///
/// Чего здесь нет и не будет (architecture.md, 7; решение 3): текстов запросов,
/// выдач поиска, журнала вызовов инструментов. У справочника судов нет и
/// времени встреч: оно связало бы суд с моментом поиска (12.3).
///
/// Сжатый HTML — последний столбец: длинное значение уходит в страницы
/// переполнения, и чтение остальных столбцов их не трогает. Сумму размеров для
/// потолка кэша отдаёт индекс `documents_size`, не читая строк.
///
/// До выпуска миграция менялась на месте; базы прежней редакции доводит до
/// нынешней [`repair_prerelease`].
const V1_INITIAL: &str = "
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE documents (
    section        TEXT    NOT NULL,
    doc_id         TEXT    NOT NULL,
    size           INTEGER NOT NULL,
    parser_version INTEGER NOT NULL,
    fetched_at     INTEGER NOT NULL,
    html_z         BLOB    NOT NULL,
    PRIMARY KEY (section, doc_id)
);
CREATE INDEX documents_fetched_at ON documents (fetched_at);
CREATE INDEX documents_size ON documents (size);

CREATE TABLE courts (
    section   TEXT    NOT NULL,
    name      TEXT    NOT NULL,
    name_norm TEXT    NOT NULL,
    court_id  TEXT,
    seen      INTEGER NOT NULL,
    PRIMARY KEY (section, name)
);
";

/// Задания сбора выборки (architecture.md, 7 и 9.4): параметры, план, ход,
/// отчёт; части, полученные страницы выдачи и отобранные строки — всё, что
/// нужно, чтобы продолжить задание после перезапуска.
///
/// Задание удаляется целиком, вместе с параметрами, через срок хранения после
/// завершения (обработчик очистки `sampling`). Дочерние таблицы ссылаются на
/// `jobs` с каскадным удалением; обработчик очистки удаляет их и явно.
const V2_JOBS: &str = "
CREATE TABLE jobs (
    job_id        TEXT    PRIMARY KEY,
    run_id        INTEGER NOT NULL,
    params_json   TEXT    NOT NULL,
    state         TEXT    NOT NULL,
    created_at    INTEGER NOT NULL,
    started_at    INTEGER,
    finished_at   INTEGER,
    expires_at    INTEGER,
    plan_json     TEXT,
    progress_json TEXT,
    report_json   TEXT,
    error_json    TEXT
);
CREATE INDEX jobs_state ON jobs (state, created_at);
CREATE INDEX jobs_finished_at ON jobs (finished_at);

CREATE TABLE job_parts (
    job_id    TEXT    NOT NULL REFERENCES jobs (job_id) ON DELETE CASCADE,
    part_key  TEXT    NOT NULL,
    position  INTEGER NOT NULL,
    part_json TEXT    NOT NULL,
    PRIMARY KEY (job_id, part_key)
);

CREATE TABLE job_pages (
    job_id    TEXT    NOT NULL REFERENCES jobs (job_id) ON DELETE CASCADE,
    part_key  TEXT    NOT NULL,
    page      INTEGER NOT NULL,
    status    TEXT    NOT NULL,
    attempts  INTEGER NOT NULL,
    data_json TEXT    NOT NULL,
    PRIMARY KEY (job_id, part_key, page)
);

CREATE TABLE job_rows (
    job_id       TEXT    NOT NULL REFERENCES jobs (job_id) ON DELETE CASCADE,
    row_index    INTEGER NOT NULL,
    part_key     TEXT    NOT NULL,
    part_label   TEXT    NOT NULL,
    doc_id       TEXT    NOT NULL,
    section      TEXT    NOT NULL,
    card_json    TEXT    NOT NULL,
    weight       REAL    NOT NULL,
    header_json  TEXT,
    text_excerpt TEXT,
    text_error   TEXT,
    PRIMARY KEY (job_id, row_index)
);
";

/// Аренда заданий (`store::jobs`): несколько процессов на одном файле базы
/// не выполняют одно задание одновременно. `lease_owner` — случайный номер
/// экземпляра обработчика (о запросах ничего не говорит), `lease_until` —
/// срок аренды, миллисекунды Unix. У прежних заданий аренды нет: их может
/// взять любой процесс.
const V3_JOB_LEASE: &str = "
ALTER TABLE jobs ADD COLUMN lease_owner TEXT;
ALTER TABLE jobs ADD COLUMN lease_until INTEGER;
";

/// Все миграции по возрастанию версии, без пропусков, начиная с 1.
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        sql: V1_INITIAL,
    },
    Migration {
        version: 2,
        sql: V2_JOBS,
    },
    Migration {
        version: 3,
        sql: V3_JOB_LEASE,
    },
];

/// Версия схемы, которую знает эта сборка.
pub const SCHEMA_VERSION: u32 = MIGRATIONS[MIGRATIONS.len() - 1].version;

/// Версия схемы, записанная в базе; 0 — база пустая.
pub(crate) fn current_version(conn: &Connection) -> anyhow::Result<u32> {
    let has_meta: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')",
        [],
        |r| r.get(0),
    )?;
    if !has_meta {
        return Ok(0);
    }
    let value: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![SCHEMA_VERSION_KEY],
            |r| r.get(0),
        )
        .optional()?;
    match value {
        None => Ok(0),
        Some(v) => v
            .trim()
            .parse()
            .with_context(|| format!("в meta некорректная версия схемы: {v:?}")),
    }
}

/// Применяет недостающие миграции в одной транзакции и возвращает итоговую версию.
///
/// Транзакция берёт блокировку записи сразу (`IMMEDIATE`): два процесса,
/// открывающие один файл одновременно, применяют миграции по очереди.
pub(crate) fn migrate(conn: &mut Connection) -> anyhow::Result<u32> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = current_version(&tx)?;
    if current > SCHEMA_VERSION {
        bail!(
            "схема базы (версия {current}) новее, чем знает эта сборка \
             (версия {SCHEMA_VERSION}); обновите sudact-mcp-rs"
        );
    }
    for m in MIGRATIONS.iter().filter(|m| m.version > current) {
        tx.execute_batch(m.sql)
            .with_context(|| format!("миграция схемы {} не применилась", m.version))?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![SCHEMA_VERSION_KEY, m.version.to_string()],
        )?;
    }
    let scrub = current >= 1 && repair_prerelease(&tx)?;
    tx.commit()?;
    if scrub {
        // Переписывает файл без свободных страниц, где остались прежние
        // значения, и обнуляет журнал WAL с их старыми копиями. Схема уже
        // исправлена, поэтому неудача (файл занят другим процессом) работе
        // не мешает.
        let scrubbed = conn
            .execute_batch("VACUUM")
            .and_then(|()| conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())));
        if let Err(e) = scrubbed {
            tracing::warn!(error = %e, "не удалось переписать базу после исправления схемы");
        }
    }
    Ok(SCHEMA_VERSION)
}

/// Доводит базу, созданную прежней редакцией миграции 1 (до выпуска), до
/// нынешней: удаляет из справочника судов столбцы времени встреч
/// `first_seen` и `last_seen` вместе со значениями и добавляет индекс размеров
/// кэша. Возвращает `true`, если удалены столбцы: тогда файл нужно переписать.
fn repair_prerelease(tx: &Connection) -> anyhow::Result<bool> {
    let columns = {
        let mut stmt = tx.prepare("SELECT name FROM pragma_table_info('courts')")?;
        stmt.query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut dropped = false;
    for legacy in ["first_seen", "last_seen"] {
        if columns.iter().any(|c| c == legacy) {
            tx.execute_batch(&format!("ALTER TABLE courts DROP COLUMN {legacy}"))
                .with_context(|| format!("не удалось удалить столбец courts.{legacy}"))?;
            dropped = true;
        }
    }
    tx.execute_batch("CREATE INDEX IF NOT EXISTS documents_size ON documents (size)")?;
    Ok(dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_are_contiguous_from_one() {
        for (i, m) in MIGRATIONS.iter().enumerate() {
            assert_eq!(
                m.version as usize,
                i + 1,
                "пропуск или повтор номера миграции"
            );
            assert!(!m.sql.trim().is_empty());
        }
        assert_eq!(SCHEMA_VERSION as usize, MIGRATIONS.len());
    }

    #[test]
    fn migrate_twice_is_noop() {
        let mut conn = Connection::open_in_memory().unwrap();
        assert_eq!(current_version(&conn).unwrap(), 0);
        assert_eq!(migrate(&mut conn).unwrap(), SCHEMA_VERSION);
        assert_eq!(current_version(&conn).unwrap(), SCHEMA_VERSION);
        // повторное применение не пытается создать таблицы заново
        assert_eq!(migrate(&mut conn).unwrap(), SCHEMA_VERSION);
        assert_eq!(current_version(&conn).unwrap(), SCHEMA_VERSION);
    }

    #[test]
    fn newer_schema_is_rejected() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn.execute(
            "UPDATE meta SET value = ?1 WHERE key = ?2",
            params![(SCHEMA_VERSION + 1).to_string(), SCHEMA_VERSION_KEY],
        )
        .unwrap();
        let err = migrate(&mut conn).unwrap_err().to_string();
        assert!(err.contains("новее"), "{err}");
    }

    #[test]
    fn garbage_version_is_an_error() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn.execute(
            "UPDATE meta SET value = 'abc' WHERE key = ?1",
            params![SCHEMA_VERSION_KEY],
        )
        .unwrap();
        assert!(migrate(&mut conn).is_err());
    }
}
