//! Справочник судов: названия, встреченные в выдачах, и число встреч.
//!
//! Справочник растёт сам (architecture.md, 7) и служит первым шагом
//! `sudact_find_court` (8.6): подбор названия суда со временем обходится без
//! запросов к сайту. Хранится название без хвоста категории и, если известен,
//! идентификатор страницы суда. Кто и что искал, по справочнику не понять.
//!
//! Сравнение без учёта регистра делается в Rust: `LOWER` в SQLite понимает
//! только латиницу. Поэтому рядом с названием хранится его нормализованная
//! форма `name_norm`.

use rusqlite::types::Value;
use rusqlite::{Connection, params, params_from_iter};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::to_u64;
use crate::domain::{EntityId, Section};

/// Самое длинное название суда, которое принимается в справочник.
/// Длиннее — явно не название, а мусор разбора.
const MAX_NAME_CHARS: usize = 500;

/// Сколько слов запроса учитывается при поиске.
const MAX_QUERY_WORDS: usize = 32;

/// Суд, встреченный в выдаче.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CourtSighting {
    /// Название без хвоста категории (`Card::court_canonical`).
    pub canonical: String,
    /// Идентификатор страницы суда, если он известен из выдачи.
    pub court_id: Option<EntityId>,
}

impl CourtSighting {
    pub fn new(canonical: impl Into<String>, court_id: Option<EntityId>) -> Self {
        CourtSighting {
            canonical: canonical.into(),
            court_id,
        }
    }
}

/// Запись справочника судов.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CourtEntry {
    /// Раздел sudact, в выдачах которого встречен суд.
    pub section: Section,
    /// Название суда как на сайте, без хвоста категории.
    pub name: String,
    /// Идентификатор страницы суда на sudact, если известен.
    pub court_id: Option<EntityId>,
    /// Сколько раз суд встретился в выдачах.
    pub seen: u64,
}

/// Нормализует название или запрос для сравнения: нижний регистр (Юникод),
/// «ё» → «е», любые тире → дефис, прочие знаки препинания → пробел,
/// одиночные дефисы по краям слов отбрасываются, пробелы схлопываются.
pub(crate) fn normalize(s: &str) -> String {
    let spaced: String = s
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'ё' => 'е',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            c if c.is_alphanumeric() || c == '-' => c,
            _ => ' ',
        })
        .collect();
    words(&spaced).collect::<Vec<_>>().join(" ")
}

/// Слова уже нормализованной строки.
fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split_whitespace()
        .map(|w| w.trim_matches('-'))
        .filter(|w| !w.is_empty())
}

/// Название для показа: обрезанные края, схлопнутые пробелы.
fn clean_name(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

const UPSERT: &str = "
INSERT INTO courts (section, name, name_norm, court_id, seen, first_seen, last_seen)
VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5)
ON CONFLICT (section, name) DO UPDATE SET
    name_norm = excluded.name_norm,
    court_id  = COALESCE(excluded.court_id, courts.court_id),
    seen      = courts.seen + 1,
    last_seen = excluded.last_seen";

/// Учитывает встречи судов: каждая встреча увеличивает `seen` на единицу.
/// Пустые и неправдоподобно длинные названия пропускаются.
pub(super) fn record(
    conn: &mut Connection,
    section: Section,
    sightings: &[CourtSighting],
    now: i64,
) -> anyhow::Result<()> {
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare_cached(UPSERT)?;
        for s in sightings {
            let name = clean_name(&s.canonical);
            if name.chars().count() > MAX_NAME_CHARS {
                continue;
            }
            let norm = normalize(&name);
            if norm.is_empty() {
                continue;
            }
            stmt.execute(params![
                section.as_str(),
                name,
                norm,
                s.court_id.as_ref().map(EntityId::as_str),
                now
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Ищет суды: каждое слово запроса должно входить в нормализованное название.
/// Порядок — по числу встреч, затем по названию. Пустой запрос — самые частые.
pub(super) fn find(
    conn: &Connection,
    section: Option<Section>,
    query: &str,
    limit: usize,
) -> anyhow::Result<Vec<CourtEntry>> {
    let norm = normalize(query);
    let mut terms: Vec<&str> = Vec::new();
    for w in words(&norm) {
        if terms.len() == MAX_QUERY_WORDS {
            break;
        }
        if !terms.contains(&w) {
            terms.push(w);
        }
    }

    let mut sql = String::from("SELECT section, name, court_id, seen FROM courts WHERE 1 = 1");
    let mut args: Vec<Value> = Vec::with_capacity(terms.len() + 2);
    if let Some(s) = section {
        sql.push_str(" AND section = ?");
        args.push(Value::Text(s.as_str().to_string()));
    }
    for t in terms {
        // instr — точное вхождение подстроки, без особых символов LIKE
        sql.push_str(" AND instr(name_norm, ?) > 0");
        args.push(Value::Text(t.to_string()));
    }
    sql.push_str(" ORDER BY seen DESC, name ASC LIMIT ?");
    args.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (section, name, court_id, seen) = row?;
        let Some(section) = Section::parse(&section) else {
            tracing::warn!(
                section,
                "в справочнике судов неизвестный раздел, запись пропущена"
            );
            continue;
        };
        out.push(CourtEntry {
            section,
            name,
            court_id: court_id.as_deref().and_then(EntityId::parse),
            seen: to_u64(seen),
        });
    }
    Ok(out)
}

/// Число записей справочника.
pub(super) fn count(conn: &Connection) -> anyhow::Result<u64> {
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM courts", [], |r| r.get(0))?;
    Ok(to_u64(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_cyrillic_and_punctuation() {
        assert_eq!(
            normalize("Московский  районный суд (Город Санкт-Петербург)"),
            "московский районный суд город санкт-петербург"
        );
        assert_eq!(normalize("ЁЛКИНСКИЙ суд"), "елкинский суд");
        assert_eq!(
            normalize("Арбитражный суд г.Москвы"),
            "арбитражный суд г москвы"
        );
        assert_eq!(normalize("Суд — Гражданское"), "суд гражданское");
        assert_eq!(normalize("Санкт\u{2011}Петербург"), "санкт-петербург");
        assert_eq!(normalize("  ---  "), "");
        assert_eq!(normalize("100%_суд"), "100 суд");
    }

    #[test]
    fn clean_name_collapses_spaces() {
        assert_eq!(clean_name("  Суд \n  района "), "Суд района");
    }
}
