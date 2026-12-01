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
/// выдач поиска, журнала вызовов инструментов.
const V1_INITIAL: &str = "
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE documents (
    section        TEXT    NOT NULL,
    doc_id         TEXT    NOT NULL,
    html_z         BLOB    NOT NULL,
    size           INTEGER NOT NULL,
    parser_version INTEGER NOT NULL,
    fetched_at     INTEGER NOT NULL,
    PRIMARY KEY (section, doc_id)
);
CREATE INDEX documents_fetched_at ON documents (fetched_at);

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
";

/// Все миграции по возрастанию версии, без пропусков, начиная с 1.
pub const MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    sql: V1_INITIAL,
}];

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
    tx.commit()?;
    Ok(SCHEMA_VERSION)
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
