//! Таблицы заданий сбора выборки (architecture.md, 7 и 9.4).
//!
//! Здесь только доступ к данным: синхронные функции над соединением, которые
//! модуль `sampling` вызывает через [`Store::call`](super::Store::call). Смысл
//! значений (план, ход, отчёт, состав страниц) знает `sampling`; хранилище
//! держит их как JSON.
//!
//! - `jobs` — задание: параметры, состояние, времена, план, ход, отчёт, ошибка;
//! - `job_parts` — части выборки после планирования;
//! - `job_pages` — полученные страницы выдачи по частям: номер страницы и
//!   компактный список карточек — достаточно, чтобы продолжить задание без
//!   повторных запросов;
//! - `job_rows` — отобранные строки с весами и, когда получены, текстами.
//!
//! **Защита от устаревшего исполнителя.** У задания есть `run_id`: он
//! выдаётся при создании и не меняется при продолжении после перезапуска.
//! Каждая запись исполнителя проверяет в той же транзакции, что задание
//! существует, его `run_id` совпадает, а состояние — `queued` или `running`.
//! Если задание удалено, пересоздано (`fresh`) или отменено, запись не
//! делается, и исполнитель останавливается.
//!
//! Время — миллисекунды Unix, UTC ([`db_time`](super::db_time)).

use rusqlite::{Connection, OptionalExtension as _, Row, params};

/// Состояния, в которых задание ещё выполняется (или ждёт очереди).
pub const ACTIVE_STATES: [&str; 2] = ["queued", "running"];

/// Состояния завершённого задания.
pub const FINISHED_STATES: [&str; 3] = ["done", "failed", "cancelled"];

/// Строка таблицы `jobs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRecord {
    pub job_id: String,
    /// Номер исполнения: меняется только при пересоздании задания.
    pub run_id: i64,
    pub params_json: String,
    /// `queued`, `running`, `done`, `failed`, `cancelled`.
    pub state: String,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub plan_json: Option<String>,
    pub progress_json: Option<String>,
    pub report_json: Option<String>,
    pub error_json: Option<String>,
}

impl JobRecord {
    /// Задание ещё выполняется или ждёт очереди.
    pub fn is_active(&self) -> bool {
        ACTIVE_STATES.contains(&self.state.as_str())
    }
}

/// Полученная страница выдачи части.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageRecord {
    /// Ключ части (или узла разведки).
    pub part_key: String,
    pub page: u32,
    /// `ok`, `empty`, `relaxed`, `failed`.
    pub status: String,
    /// Сколько раз страницу запрашивали.
    pub attempts: u32,
    /// Число найденного, карточки, причина сбоя — JSON модуля `sampling`.
    pub data_json: String,
}

/// Часть выборки после планирования.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartRecord {
    pub part_key: String,
    /// Порядок части в отчёте.
    pub position: u32,
    pub part_json: String,
}

/// Отобранная строка выборки.
#[derive(Debug, Clone, PartialEq)]
pub struct RowRecord {
    pub row_index: u32,
    pub part_key: String,
    pub part_label: String,
    pub doc_id: String,
    pub section: String,
    pub card_json: String,
    pub weight: f64,
    pub header_json: Option<String>,
    pub text_excerpt: Option<String>,
    pub text_error: Option<String>,
}

impl RowRecord {
    /// Текст уже получен или окончательно не получен: повторно не запрашивать.
    pub fn text_settled(&self) -> bool {
        self.text_excerpt.is_some() || self.text_error.is_some()
    }
}

fn to_u32(v: i64) -> u32 {
    u32::try_from(v).unwrap_or(0)
}

const JOB_COLUMNS: &str = "job_id, run_id, params_json, state, created_at, started_at, \
     finished_at, expires_at, plan_json, progress_json, report_json, error_json";

fn job_from_row(r: &Row<'_>) -> rusqlite::Result<JobRecord> {
    Ok(JobRecord {
        job_id: r.get(0)?,
        run_id: r.get(1)?,
        params_json: r.get(2)?,
        state: r.get(3)?,
        created_at: r.get(4)?,
        started_at: r.get(5)?,
        finished_at: r.get(6)?,
        expires_at: r.get(7)?,
        plan_json: r.get(8)?,
        progress_json: r.get(9)?,
        report_json: r.get(10)?,
        error_json: r.get(11)?,
    })
}

fn row_from_row(r: &Row<'_>) -> rusqlite::Result<RowRecord> {
    Ok(RowRecord {
        row_index: to_u32(r.get(0)?),
        part_key: r.get(1)?,
        part_label: r.get(2)?,
        doc_id: r.get(3)?,
        section: r.get(4)?,
        card_json: r.get(5)?,
        weight: r.get(6)?,
        header_json: r.get(7)?,
        text_excerpt: r.get(8)?,
        text_error: r.get(9)?,
    })
}

/// Проверка исполнителя: задание есть, `run_id` совпадает, оно не завершено.
pub fn is_current(conn: &Connection, job_id: &str, run_id: i64) -> anyhow::Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM jobs WHERE job_id = ?1 AND run_id = ?2
               AND state IN ('queued', 'running')",
            params![job_id, run_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Создаёт задание вместе с уже полученными страницами (разведка плана).
/// `false` — задание с таким номером уже есть; тогда ничего не меняется.
pub fn insert_job(
    conn: &mut Connection,
    job: &JobRecord,
    pages: &[PageRecord],
) -> anyhow::Result<bool> {
    let tx = conn.transaction()?;
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO jobs (job_id, run_id, params_json, state, created_at,
             started_at, finished_at, expires_at, plan_json, progress_json, report_json, error_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            job.job_id,
            job.run_id,
            job.params_json,
            job.state,
            job.created_at,
            job.started_at,
            job.finished_at,
            job.expires_at,
            job.plan_json,
            job.progress_json,
            job.report_json,
            job.error_json
        ],
    )?;
    if inserted == 0 {
        return Ok(false);
    }
    {
        let mut stmt = tx.prepare(
            "INSERT OR REPLACE INTO job_pages (job_id, part_key, page, status, attempts, data_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for p in pages {
            stmt.execute(params![
                job.job_id,
                p.part_key,
                p.page,
                p.status,
                p.attempts,
                p.data_json
            ])?;
        }
    }
    tx.commit()?;
    Ok(true)
}

/// Задание по номеру.
pub fn get_job(conn: &Connection, job_id: &str) -> anyhow::Result<Option<JobRecord>> {
    Ok(conn
        .query_row(
            &format!("SELECT {JOB_COLUMNS} FROM jobs WHERE job_id = ?1"),
            params![job_id],
            job_from_row,
        )
        .optional()?)
}

/// Все задания: новые первыми.
pub fn list_jobs(conn: &Connection) -> anyhow::Result<Vec<JobRecord>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {JOB_COLUMNS} FROM jobs ORDER BY created_at DESC, job_id"
    ))?;
    let rows = stmt
        .query_map([], job_from_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Следующее задание для исполнителя: сначала прерванные (`running` — после
/// перезапуска), затем ждущие очереди, по времени создания.
pub fn next_runnable(conn: &Connection) -> anyhow::Result<Option<JobRecord>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {JOB_COLUMNS} FROM jobs WHERE state IN ('queued', 'running')
                 ORDER BY CASE state WHEN 'running' THEN 0 ELSE 1 END, created_at, job_id
                 LIMIT 1"
            ),
            [],
            job_from_row,
        )
        .optional()?)
}

/// Номера заданий, которые ещё выполняются или ждут очереди.
pub fn active_ids(conn: &Connection) -> anyhow::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT job_id FROM jobs WHERE state IN ('queued', 'running') ORDER BY created_at, job_id",
    )?;
    let ids = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    Ok(ids)
}

/// Число заданий по состояниям.
pub fn counts_by_state(conn: &Connection) -> anyhow::Result<Vec<(String, u64)>> {
    let mut stmt =
        conn.prepare("SELECT state, COUNT(*) FROM jobs GROUP BY state ORDER BY state")?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                u64::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn delete_children(conn: &Connection, job_id: &str) -> anyhow::Result<u64> {
    let mut n = 0u64;
    for table in ["job_rows", "job_pages", "job_parts"] {
        n += conn.execute(
            &format!("DELETE FROM {table} WHERE job_id = ?1"),
            params![job_id],
        )? as u64;
    }
    Ok(n)
}

/// Удаляет задание целиком: строки, страницы, части, параметры.
/// `false` — задания не было.
pub fn delete_job(conn: &mut Connection, job_id: &str) -> anyhow::Result<bool> {
    let tx = conn.transaction()?;
    delete_children(&tx, job_id)?;
    let n = tx.execute("DELETE FROM jobs WHERE job_id = ?1", params![job_id])?;
    tx.commit()?;
    Ok(n > 0)
}

/// Удаляет завершённые задания, завершившиеся не позже `cutoff`, со всеми
/// строками, страницами, частями и параметрами. Возвращает число удалённых
/// записей во всех таблицах.
pub fn delete_finished_before(conn: &mut Connection, cutoff: i64) -> anyhow::Result<u64> {
    let tx = conn.transaction()?;
    let ids: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT job_id FROM jobs
             WHERE state IN ('done', 'failed', 'cancelled')
               AND finished_at IS NOT NULL AND finished_at <= ?1",
        )?;
        stmt.query_map(params![cutoff], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut n = 0u64;
    for id in &ids {
        n += delete_children(&tx, id)?;
        n += tx.execute("DELETE FROM jobs WHERE job_id = ?1", params![id])? as u64;
    }
    tx.commit()?;
    Ok(n)
}

/// Исполнитель взял задание: `running`, время начала (если его ещё не было).
pub fn mark_running(
    conn: &Connection,
    job_id: &str,
    run_id: i64,
    now: i64,
) -> anyhow::Result<bool> {
    let n = conn.execute(
        "UPDATE jobs SET state = 'running', started_at = COALESCE(started_at, ?3)
         WHERE job_id = ?1 AND run_id = ?2 AND state IN ('queued', 'running')",
        params![job_id, run_id, now],
    )?;
    Ok(n > 0)
}

/// Сохраняет полученную страницу и ход выполнения одной транзакцией.
pub fn put_page(
    conn: &mut Connection,
    job_id: &str,
    run_id: i64,
    page: &PageRecord,
    progress_json: &str,
) -> anyhow::Result<bool> {
    let tx = conn.transaction()?;
    if !is_current(&tx, job_id, run_id)? {
        return Ok(false);
    }
    tx.execute(
        "INSERT OR REPLACE INTO job_pages (job_id, part_key, page, status, attempts, data_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            job_id,
            page.part_key,
            page.page,
            page.status,
            page.attempts,
            page.data_json
        ],
    )?;
    tx.execute(
        "UPDATE jobs SET progress_json = ?2 WHERE job_id = ?1",
        params![job_id, progress_json],
    )?;
    tx.commit()?;
    Ok(true)
}

/// Все полученные страницы задания.
pub fn load_pages(conn: &Connection, job_id: &str) -> anyhow::Result<Vec<PageRecord>> {
    let mut stmt = conn.prepare(
        "SELECT part_key, page, status, attempts, data_json FROM job_pages
         WHERE job_id = ?1 ORDER BY part_key, page",
    )?;
    let rows = stmt
        .query_map(params![job_id], |r| {
            Ok(PageRecord {
                part_key: r.get(0)?,
                page: to_u32(r.get(1)?),
                status: r.get(2)?,
                attempts: to_u32(r.get(3)?),
                data_json: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Обновляет ход выполнения.
pub fn update_progress(
    conn: &Connection,
    job_id: &str,
    run_id: i64,
    progress_json: &str,
) -> anyhow::Result<bool> {
    let n = conn.execute(
        "UPDATE jobs SET progress_json = ?3
         WHERE job_id = ?1 AND run_id = ?2 AND state IN ('queued', 'running')",
        params![job_id, run_id, progress_json],
    )?;
    Ok(n > 0)
}

/// Уточнённый план (после разведки внутри задания) и ход выполнения.
pub fn save_plan(
    conn: &Connection,
    job_id: &str,
    run_id: i64,
    plan_json: &str,
    progress_json: &str,
) -> anyhow::Result<bool> {
    let n = conn.execute(
        "UPDATE jobs SET plan_json = ?3, progress_json = ?4
         WHERE job_id = ?1 AND run_id = ?2 AND state IN ('queued', 'running')",
        params![job_id, run_id, plan_json, progress_json],
    )?;
    Ok(n > 0)
}

/// Заменяет список частей задания.
pub fn save_parts(
    conn: &mut Connection,
    job_id: &str,
    run_id: i64,
    parts: &[PartRecord],
) -> anyhow::Result<bool> {
    let tx = conn.transaction()?;
    if !is_current(&tx, job_id, run_id)? {
        return Ok(false);
    }
    tx.execute("DELETE FROM job_parts WHERE job_id = ?1", params![job_id])?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO job_parts (job_id, part_key, position, part_json) VALUES (?1, ?2, ?3, ?4)",
        )?;
        for p in parts {
            stmt.execute(params![job_id, p.part_key, p.position, p.part_json])?;
        }
    }
    tx.commit()?;
    Ok(true)
}

/// Части задания в порядке отчёта.
pub fn load_parts(conn: &Connection, job_id: &str) -> anyhow::Result<Vec<PartRecord>> {
    let mut stmt = conn.prepare(
        "SELECT part_key, position, part_json FROM job_parts WHERE job_id = ?1 ORDER BY position",
    )?;
    let rows = stmt
        .query_map(params![job_id], |r| {
            Ok(PartRecord {
                part_key: r.get(0)?,
                position: to_u32(r.get(1)?),
                part_json: r.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Записывает отобранные строки. У строки с тем же номером и тем же
/// документом полученный текст сохраняется (продолжение после перезапуска);
/// у строки, где документ сменился, текст сбрасывается. Строки сверх нового
/// числа удаляются.
pub fn save_rows(
    conn: &mut Connection,
    job_id: &str,
    run_id: i64,
    rows: &[RowRecord],
    progress_json: &str,
) -> anyhow::Result<bool> {
    let tx = conn.transaction()?;
    if !is_current(&tx, job_id, run_id)? {
        return Ok(false);
    }
    {
        let mut stmt = tx.prepare(
            "INSERT INTO job_rows (job_id, row_index, part_key, part_label, doc_id, section,
                 card_json, weight, header_json, text_excerpt, text_error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT (job_id, row_index) DO UPDATE SET
                 header_json = CASE WHEN job_rows.doc_id = excluded.doc_id
                                    THEN job_rows.header_json ELSE excluded.header_json END,
                 text_excerpt = CASE WHEN job_rows.doc_id = excluded.doc_id
                                     THEN job_rows.text_excerpt ELSE excluded.text_excerpt END,
                 text_error = CASE WHEN job_rows.doc_id = excluded.doc_id
                                   THEN job_rows.text_error ELSE excluded.text_error END,
                 part_key = excluded.part_key,
                 part_label = excluded.part_label,
                 doc_id = excluded.doc_id,
                 section = excluded.section,
                 card_json = excluded.card_json,
                 weight = excluded.weight",
        )?;
        for r in rows {
            stmt.execute(params![
                job_id,
                r.row_index,
                r.part_key,
                r.part_label,
                r.doc_id,
                r.section,
                r.card_json,
                r.weight,
                r.header_json,
                r.text_excerpt,
                r.text_error
            ])?;
        }
    }
    tx.execute(
        "DELETE FROM job_rows WHERE job_id = ?1 AND row_index >= ?2",
        params![job_id, rows.len() as i64],
    )?;
    tx.execute(
        "UPDATE jobs SET progress_json = ?2 WHERE job_id = ?1",
        params![job_id, progress_json],
    )?;
    tx.commit()?;
    Ok(true)
}

/// Текст строки (или причина, по которой его нет) и ход выполнения.
#[allow(clippy::too_many_arguments)]
pub fn set_row_text(
    conn: &mut Connection,
    job_id: &str,
    run_id: i64,
    row_index: u32,
    header_json: Option<&str>,
    text_excerpt: Option<&str>,
    text_error: Option<&str>,
    progress_json: Option<&str>,
) -> anyhow::Result<bool> {
    let tx = conn.transaction()?;
    if !is_current(&tx, job_id, run_id)? {
        return Ok(false);
    }
    tx.execute(
        "UPDATE job_rows SET header_json = ?3, text_excerpt = ?4, text_error = ?5
         WHERE job_id = ?1 AND row_index = ?2",
        params![job_id, row_index, header_json, text_excerpt, text_error],
    )?;
    if let Some(p) = progress_json {
        tx.execute(
            "UPDATE jobs SET progress_json = ?2 WHERE job_id = ?1",
            params![job_id, p],
        )?;
    }
    tx.commit()?;
    Ok(true)
}

/// Строки задания с `offset`, не больше `limit`.
pub fn load_rows(
    conn: &Connection,
    job_id: &str,
    offset: u32,
    limit: u32,
) -> anyhow::Result<Vec<RowRecord>> {
    let mut stmt = conn.prepare(
        "SELECT row_index, part_key, part_label, doc_id, section, card_json, weight,
                header_json, text_excerpt, text_error
         FROM job_rows WHERE job_id = ?1 AND row_index >= ?2
         ORDER BY row_index LIMIT ?3",
    )?;
    let rows = stmt
        .query_map(params![job_id, offset, limit], row_from_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Число строк задания.
pub fn count_rows(conn: &Connection, job_id: &str) -> anyhow::Result<u32> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM job_rows WHERE job_id = ?1",
        params![job_id],
        |r| r.get(0),
    )?;
    Ok(to_u32(n))
}

/// Завершает задание: состояние, времена, отчёт, ошибка, итоговый ход.
#[allow(clippy::too_many_arguments)]
pub fn finish_job(
    conn: &Connection,
    job_id: &str,
    run_id: i64,
    state: &str,
    finished_at: i64,
    expires_at: i64,
    report_json: Option<&str>,
    error_json: Option<&str>,
    progress_json: &str,
) -> anyhow::Result<bool> {
    let n = conn.execute(
        "UPDATE jobs SET state = ?3, finished_at = ?4, expires_at = ?5,
             report_json = ?6, error_json = ?7, progress_json = ?8
         WHERE job_id = ?1 AND run_id = ?2 AND state IN ('queued', 'running')",
        params![
            job_id,
            run_id,
            state,
            finished_at,
            expires_at,
            report_json,
            error_json,
            progress_json
        ],
    )?;
    Ok(n > 0)
}

/// Отмена: задание в очереди или в работе становится `cancelled`.
/// `false` — задание уже завершено или его нет.
pub fn cancel_job(
    conn: &Connection,
    job_id: &str,
    finished_at: i64,
    expires_at: i64,
) -> anyhow::Result<bool> {
    let n = conn.execute(
        "UPDATE jobs SET state = 'cancelled', finished_at = ?2, expires_at = ?3
         WHERE job_id = ?1 AND state IN ('queued', 'running')",
        params![job_id, finished_at, expires_at],
    )?;
    Ok(n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::schema;

    fn conn() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        schema::migrate(&mut c).unwrap();
        c
    }

    fn job(id: &str, run_id: i64, state: &str, created_at: i64) -> JobRecord {
        JobRecord {
            job_id: id.into(),
            run_id,
            params_json: "{}".into(),
            state: state.into(),
            created_at,
            started_at: None,
            finished_at: None,
            expires_at: None,
            plan_json: None,
            progress_json: None,
            report_json: None,
            error_json: None,
        }
    }

    fn page(key: &str, n: u32) -> PageRecord {
        PageRecord {
            part_key: key.into(),
            page: n,
            status: "ok".into(),
            attempts: 1,
            data_json: "{}".into(),
        }
    }

    fn row(i: u32, doc: &str) -> RowRecord {
        RowRecord {
            row_index: i,
            part_key: "r".into(),
            part_label: "весь запрос".into(),
            doc_id: doc.into(),
            section: "regular".into(),
            card_json: "{}".into(),
            weight: 2.5,
            header_json: None,
            text_excerpt: None,
            text_error: None,
        }
    }

    #[test]
    fn insert_is_idempotent_and_guarded() {
        let mut c = conn();
        assert!(insert_job(&mut c, &job("a", 1, "queued", 10), &[page("r", 1)]).unwrap());
        assert!(!insert_job(&mut c, &job("a", 2, "queued", 11), &[]).unwrap());
        assert_eq!(get_job(&c, "a").unwrap().unwrap().run_id, 1);
        assert_eq!(load_pages(&c, "a").unwrap().len(), 1);
        // чужой run_id не пишет
        assert!(!put_page(&mut c, "a", 2, &page("r", 2), "{}").unwrap());
        assert!(put_page(&mut c, "a", 1, &page("r", 2), "{\"x\":1}").unwrap());
        assert_eq!(load_pages(&c, "a").unwrap().len(), 2);
        assert!(mark_running(&c, "a", 1, 20).unwrap());
        assert_eq!(get_job(&c, "a").unwrap().unwrap().started_at, Some(20));
        // отменённое задание исполнитель больше не пишет
        assert!(cancel_job(&c, "a", 30, 40).unwrap());
        assert!(!cancel_job(&c, "a", 30, 40).unwrap());
        assert!(!put_page(&mut c, "a", 1, &page("r", 3), "{}").unwrap());
        assert!(!finish_job(&c, "a", 1, "done", 1, 2, None, None, "{}").unwrap());
    }

    #[test]
    fn rows_keep_texts_for_same_doc() {
        let mut c = conn();
        insert_job(&mut c, &job("a", 1, "running", 10), &[]).unwrap();
        assert!(
            save_rows(
                &mut c,
                "a",
                1,
                &[row(0, "D1"), row(1, "D2"), row(2, "D3")],
                "{}"
            )
            .unwrap()
        );
        assert!(set_row_text(&mut c, "a", 1, 0, Some("{}"), Some("текст"), None, None).unwrap());
        assert!(set_row_text(&mut c, "a", 1, 1, None, None, Some("ошибка"), None).unwrap());
        // повтор отбора: строка 0 та же, строка 1 сменила документ, строки 2 больше нет
        assert!(save_rows(&mut c, "a", 1, &[row(0, "D1"), row(1, "D9")], "{}").unwrap());
        let rows = load_rows(&c, "a", 0, 10).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].text_excerpt.as_deref(), Some("текст"));
        assert!(rows[0].text_settled());
        assert_eq!(rows[1].doc_id, "D9");
        assert!(rows[1].text_error.is_none());
        assert_eq!(count_rows(&c, "a").unwrap(), 2);
        assert_eq!(load_rows(&c, "a", 1, 10).unwrap().len(), 1);
    }

    #[test]
    fn next_runnable_prefers_interrupted() {
        let mut c = conn();
        insert_job(&mut c, &job("q1", 1, "queued", 10), &[]).unwrap();
        insert_job(&mut c, &job("r1", 2, "running", 20), &[]).unwrap();
        insert_job(&mut c, &job("d1", 3, "done", 5), &[]).unwrap();
        assert_eq!(next_runnable(&c).unwrap().unwrap().job_id, "r1");
        assert_eq!(
            active_ids(&c).unwrap(),
            vec!["q1".to_string(), "r1".to_string()]
        );
        let counts = counts_by_state(&c).unwrap();
        assert!(counts.contains(&("queued".to_string(), 1)));
        assert_eq!(list_jobs(&c).unwrap()[0].job_id, "r1");
    }

    #[test]
    fn cleanup_removes_job_with_everything() {
        let mut c = conn();
        insert_job(&mut c, &job("old", 1, "running", 10), &[page("r", 1)]).unwrap();
        save_rows(&mut c, "old", 1, &[row(0, "D1")], "{}").unwrap();
        save_parts(
            &mut c,
            "old",
            1,
            &[PartRecord {
                part_key: "r".into(),
                position: 0,
                part_json: "{}".into(),
            }],
        )
        .unwrap();
        assert_eq!(load_parts(&c, "old").unwrap().len(), 1);
        finish_job(&c, "old", 1, "done", 100, 200, Some("{}"), None, "{}").unwrap();
        insert_job(&mut c, &job("live", 2, "queued", 10), &[page("r", 1)]).unwrap();
        // ещё не срок
        assert_eq!(delete_finished_before(&mut c, 99).unwrap(), 0);
        // задание, строки, страница, часть
        assert_eq!(delete_finished_before(&mut c, 100).unwrap(), 4);
        assert!(get_job(&c, "old").unwrap().is_none());
        assert!(get_job(&c, "live").unwrap().is_some());
        assert_eq!(load_pages(&c, "live").unwrap().len(), 1);
        assert!(delete_job(&mut c, "live").unwrap());
        assert!(!delete_job(&mut c, "live").unwrap());
        let left: i64 = c
            .query_row("SELECT COUNT(*) FROM job_pages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }
}
