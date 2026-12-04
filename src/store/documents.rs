//! Кэш актов: сжатый HTML по паре «раздел, идентификатор».
//!
//! Ключ — только раздел и идентификатор акта: по таблице нельзя понять, каким
//! запросом акт был найден (architecture.md, 7). Время в столбце `fetched_at`
//! — миллисекунды Unix (см. [`super::db_time`]).

use std::io::{Read as _, Write as _};

use chrono::{DateTime, Utc};
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use rusqlite::{Connection, OptionalExtension as _, params};

use super::{to_i64, to_u64};
use crate::domain::DocRef;

/// Акт из кэша.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedDocument {
    /// Сырой HTML страницы акта.
    pub html: String,
    /// Версия разбора, с которой акт был сохранён. Если она меньше текущей,
    /// акт разбирается заново из этого же HTML, без обращения к сайту.
    pub parser_version: u32,
    /// Когда акт получен с сайта.
    pub fetched_at: DateTime<Utc>,
}

/// Строка таблицы `documents` до распаковки.
pub(super) struct StoredDocument {
    pub html_z: Vec<u8>,
    pub parser_version: u32,
    pub fetched_at: i64,
}

/// Сжимает HTML (zlib).
pub(super) fn compress(html: &str) -> anyhow::Result<Vec<u8>> {
    let mut enc = ZlibEncoder::new(
        Vec::with_capacity(html.len() / 4 + 16),
        Compression::default(),
    );
    enc.write_all(html.as_bytes())?;
    Ok(enc.finish()?)
}

/// Распаковывает HTML; повреждённые данные и не-UTF-8 — ошибка.
pub(super) fn decompress(blob: &[u8]) -> anyhow::Result<String> {
    let mut html = String::new();
    ZlibDecoder::new(blob).read_to_string(&mut html)?;
    Ok(html)
}

/// Читает акт. Запись старше `cutoff` удаляется, и возвращается `None`.
pub(super) fn load(
    conn: &Connection,
    doc: &DocRef,
    cutoff: i64,
) -> anyhow::Result<Option<StoredDocument>> {
    let row = conn
        .query_row(
            "SELECT html_z, parser_version, fetched_at FROM documents
             WHERE section = ?1 AND doc_id = ?2",
            params![doc.section.as_str(), doc.doc_id.as_str()],
            |r| {
                Ok(StoredDocument {
                    html_z: r.get(0)?,
                    parser_version: r.get(1)?,
                    fetched_at: r.get(2)?,
                })
            },
        )
        .optional()?;
    match row {
        Some(d) if d.fetched_at < cutoff => {
            remove_version(conn, doc, d.fetched_at)?;
            Ok(None)
        }
        other => Ok(other),
    }
}

/// Удаляет запись акта, только если она не обновилась с момента чтения.
pub(super) fn remove_version(
    conn: &Connection,
    doc: &DocRef,
    fetched_at: i64,
) -> anyhow::Result<()> {
    conn.execute(
        "DELETE FROM documents WHERE section = ?1 AND doc_id = ?2 AND fetched_at = ?3",
        params![doc.section.as_str(), doc.doc_id.as_str(), fetched_at],
    )?;
    Ok(())
}

/// Сохраняет сжатый акт и держит общий размер кэша в пределах `max_bytes`,
/// вытесняя акты с самым ранним временем получения. Возвращает число
/// вытесненных актов.
///
/// Акт, который один больше всего потолка, не сохраняется; прежняя версия
/// этого акта при этом удаляется, чтобы кэш не отдавал устаревшую.
pub(super) fn save(
    conn: &mut Connection,
    doc: &DocRef,
    html_z: &[u8],
    parser_version: u32,
    now: i64,
    max_bytes: u64,
) -> anyhow::Result<u64> {
    let size = u64::try_from(html_z.len()).unwrap_or(u64::MAX);
    let tx = conn.transaction()?;
    if size > max_bytes {
        tx.execute(
            "DELETE FROM documents WHERE section = ?1 AND doc_id = ?2",
            params![doc.section.as_str(), doc.doc_id.as_str()],
        )?;
        tx.commit()?;
        return Ok(0);
    }
    tx.execute(
        "INSERT INTO documents (section, doc_id, html_z, size, parser_version, fetched_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (section, doc_id) DO UPDATE SET
             html_z = excluded.html_z,
             size = excluded.size,
             parser_version = excluded.parser_version,
             fetched_at = excluded.fetched_at",
        params![
            doc.section.as_str(),
            doc.doc_id.as_str(),
            html_z,
            to_i64(size),
            parser_version,
            now
        ],
    )?;
    let evicted = enforce_cap(&tx, max_bytes, Some(doc))?;
    tx.commit()?;
    Ok(evicted)
}

/// Вытесняет самые старые акты, пока общий размер больше `max_bytes`.
/// Акт `keep` (только что сохранённый) не трогается.
pub(super) fn enforce_cap(
    conn: &Connection,
    max_bytes: u64,
    keep: Option<&DocRef>,
) -> anyhow::Result<u64> {
    let (_, total) = totals(conn)?;
    if total <= max_bytes {
        return Ok(0);
    }
    let mut excess = total - max_bytes;
    let mut victims: Vec<(String, String)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT section, doc_id, size FROM documents ORDER BY fetched_at ASC, rowid ASC",
        )?;
        let mut rows = stmt.query([])?;
        while excess > 0 {
            let Some(row) = rows.next()? else { break };
            let section: String = row.get(0)?;
            let doc_id: String = row.get(1)?;
            let size = to_u64(row.get(2)?);
            let is_kept = keep.is_some_and(|k| {
                k.section.as_str() == section.as_str() && k.doc_id.as_str() == doc_id.as_str()
            });
            if is_kept {
                continue;
            }
            excess = excess.saturating_sub(size);
            victims.push((section, doc_id));
        }
    }
    let mut del = conn.prepare("DELETE FROM documents WHERE section = ?1 AND doc_id = ?2")?;
    for (section, doc_id) in &victims {
        del.execute(params![section, doc_id])?;
    }
    Ok(u64::try_from(victims.len()).unwrap_or(u64::MAX))
}

/// Удаляет акты, полученные раньше `cutoff`. Возвращает число удалённых.
pub(super) fn evict_expired(conn: &Connection, cutoff: i64) -> anyhow::Result<u64> {
    let n = conn.execute(
        "DELETE FROM documents WHERE fetched_at < ?1",
        params![cutoff],
    )?;
    Ok(u64::try_from(n).unwrap_or(u64::MAX))
}

/// Удаляет все акты (кэш выключен настройкой). Возвращает число удалённых.
pub(super) fn clear(conn: &Connection) -> anyhow::Result<u64> {
    let n = conn.execute("DELETE FROM documents", [])?;
    Ok(u64::try_from(n).unwrap_or(u64::MAX))
}

/// Число актов и их общий сжатый размер. Считается по индексу
/// `documents_size`, не читая строк со сжатым HTML: вызывается при каждом
/// сохранении акта, под мьютексом соединения и блокировкой записи.
pub(super) fn totals(conn: &Connection) -> anyhow::Result<(u64, u64)> {
    let (count, bytes): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM documents",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((to_u64(count), to_u64(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compression_roundtrip() {
        let html = "<p>Решение Никулинского районного суда — ёлка, «кавычки»</p>".repeat(100);
        let z = compress(&html).unwrap();
        assert!(z.len() < html.len());
        assert_eq!(decompress(&z).unwrap(), html);
    }

    #[test]
    fn empty_html_roundtrip() {
        let z = compress("").unwrap();
        assert_eq!(decompress(&z).unwrap(), "");
    }

    #[test]
    fn corrupt_blob_is_an_error() {
        assert!(decompress(b"not zlib at all").is_err());
        // корректный zlib, но внутри не UTF-8
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&[0xff, 0xfe, 0xfd]).unwrap();
        let z = enc.finish().unwrap();
        assert!(decompress(&z).is_err());
    }
}
