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
//! существует, его `run_id` совпадает, состояние — `queued` или `running`, а
//! аренда принадлежит этому исполнителю. Если задание удалено, пересоздано
//! (`fresh`), отменено или взято другим процессом, запись не делается, и
//! исполнитель останавливается.
//!
//! **Аренда (миграция 3).** Один файл базы могут открыть несколько процессов
//! (по процессу `serve` на сеанс клиента, команды `jobs`). Задание выполняет
//! только тот, кто взял аренду: `lease_owner` — случайный номер экземпляра
//! обработчика, `lease_until` — до какого момента аренда действует; владелец
//! продлевает её, пока работает. Взять задание ([`mark_running`]) можно, если
//! оно ждёт очереди или его аренда свободна, своя или истекла, и при этом
//! никакое другое задание базы не выполняется под действующей чужой арендой:
//! задания одной базы идут по очереди и между процессами. Проверка и захват —
//! один оператор `UPDATE`, поэтому два процесса не возьмут задание оба.
//!
//! Записи с проверкой и записью в одной транзакции открываются как
//! `IMMEDIATE`: блокировка записи берётся сразу, и ожидание занятой базы
//! (`busy_timeout`) действует, а не обрывается ошибкой устаревшего снимка.
//!
//! Время — миллисекунды Unix, UTC ([`db_time`](super::db_time)).

use rusqlite::{
    Connection, OptionalExtension as _, Row, Transaction, TransactionBehavior, named_params, params,
};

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

/// Исполнение задания под арендой: чьё задание и кто его выполняет.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRun {
    pub job_id: String,
    /// Номер исполнения ([`JobRecord::run_id`]).
    pub run_id: i64,
    /// Владелец аренды — экземпляр обработчика заданий.
    pub owner: String,
}

fn to_u32(v: i64) -> u32 {
    u32::try_from(v).unwrap_or(0)
}

/// Транзакция записи с блокировкой сразу (см. описание модуля).
fn write_tx(conn: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    conn.transaction_with_behavior(TransactionBehavior::Immediate)
}

/// Задание `j` может взять владелец `:owner` в момент `:now`: оно ждёт
/// очереди или его аренда свободна, своя или истекла, и никакое другое
/// задание не выполняется под действующей чужой арендой.
const CLAIMABLE: &str = "(j.state = 'queued'
       OR (j.state = 'running'
           AND (j.lease_owner IS NULL OR j.lease_owner = :owner
                OR j.lease_until IS NULL OR j.lease_until < :now)))
   AND NOT EXISTS (
       SELECT 1 FROM jobs AS o
        WHERE o.state = 'running' AND o.job_id <> j.job_id
          AND o.lease_owner IS NOT NULL AND o.lease_owner <> :owner
          AND o.lease_until IS NOT NULL AND o.lease_until >= :now)";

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

/// Проверка исполнителя: задание есть, `run_id` совпадает, оно не завершено,
/// аренда — у этого исполнителя.
pub fn is_current(conn: &Connection, run: &JobRun) -> anyhow::Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM jobs WHERE job_id = ?1 AND run_id = ?2
               AND state IN ('queued', 'running') AND lease_owner = ?3",
            params![run.job_id, run.run_id, run.owner],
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
    let tx = write_tx(conn)?;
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

/// Номера всех заданий и их исполнений (для обслуживания выгрузок).
pub fn run_ids(conn: &Connection) -> anyhow::Result<Vec<(String, i64)>> {
    let mut stmt = conn.prepare("SELECT job_id, run_id FROM jobs")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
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

/// Следующее задание, которое может взять владелец `owner` в момент `now`
/// (см. описание модуля): сначала прерванные (`running` со своей или истёкшей
/// арендой — после перезапуска или падения процесса), затем ждущие очереди,
/// по времени создания. `None` — брать нечего либо другой процесс выполняет
/// задание этой базы.
pub fn next_runnable(
    conn: &Connection,
    owner: &str,
    now: i64,
) -> anyhow::Result<Option<JobRecord>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {JOB_COLUMNS} FROM jobs AS j WHERE {CLAIMABLE}
                 ORDER BY CASE j.state WHEN 'running' THEN 0 ELSE 1 END, j.created_at, j.job_id
                 LIMIT 1"
            ),
            named_params! { ":owner": owner, ":now": now },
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
    let tx = write_tx(conn)?;
    delete_children(&tx, job_id)?;
    let n = tx.execute("DELETE FROM jobs WHERE job_id = ?1", params![job_id])?;
    tx.commit()?;
    Ok(n > 0)
}

/// Удаляет завершённые задания, завершившиеся не позже `cutoff`, со всеми
/// строками, страницами, частями и параметрами. Возвращает число удалённых
/// записей во всех таблицах.
pub fn delete_finished_before(conn: &mut Connection, cutoff: i64) -> anyhow::Result<u64> {
    let tx = write_tx(conn)?;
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

/// Исполнитель берёт задание под аренду до `until`: `running`, владелец,
/// время начала (если его ещё не было). Проверка, что задание можно взять
/// (см. описание модуля), и захват — один оператор. `false` — задание взял
/// другой процесс, оно завершено, удалено или пересоздано.
pub fn mark_running(conn: &Connection, run: &JobRun, now: i64, until: i64) -> anyhow::Result<bool> {
    let n = conn.execute(
        &format!(
            "UPDATE jobs AS j SET state = 'running', started_at = COALESCE(j.started_at, :now),
                 lease_owner = :owner, lease_until = :until
             WHERE j.job_id = :job_id AND j.run_id = :run_id AND {CLAIMABLE}"
        ),
        named_params! {
            ":owner": run.owner,
            ":now": now,
            ":until": until,
            ":job_id": run.job_id,
            ":run_id": run.run_id,
        },
    )?;
    Ok(n > 0)
}

/// Продлевает аренду до `until`. `false` — аренды у исполнителя больше нет:
/// задание отменено, удалено, пересоздано или взято другим процессом.
pub fn renew_lease(conn: &Connection, run: &JobRun, until: i64) -> anyhow::Result<bool> {
    let n = conn.execute(
        "UPDATE jobs SET lease_until = ?4
         WHERE job_id = ?1 AND run_id = ?2 AND lease_owner = ?3
           AND state IN ('queued', 'running')",
        params![run.job_id, run.run_id, run.owner, until],
    )?;
    Ok(n > 0)
}

/// Сохраняет полученную страницу и ход выполнения одной транзакцией.
pub fn put_page(
    conn: &mut Connection,
    run: &JobRun,
    page: &PageRecord,
    progress_json: &str,
) -> anyhow::Result<bool> {
    let tx = write_tx(conn)?;
    if !is_current(&tx, run)? {
        return Ok(false);
    }
    tx.execute(
        "INSERT OR REPLACE INTO job_pages (job_id, part_key, page, status, attempts, data_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            run.job_id,
            page.part_key,
            page.page,
            page.status,
            page.attempts,
            page.data_json
        ],
    )?;
    tx.execute(
        "UPDATE jobs SET progress_json = ?2 WHERE job_id = ?1",
        params![run.job_id, progress_json],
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
    run: &JobRun,
    progress_json: &str,
) -> anyhow::Result<bool> {
    let n = conn.execute(
        "UPDATE jobs SET progress_json = ?4
         WHERE job_id = ?1 AND run_id = ?2 AND lease_owner = ?3
           AND state IN ('queued', 'running')",
        params![run.job_id, run.run_id, run.owner, progress_json],
    )?;
    Ok(n > 0)
}

/// Уточнённый план (после разведки внутри задания) и ход выполнения.
pub fn save_plan(
    conn: &Connection,
    run: &JobRun,
    plan_json: &str,
    progress_json: &str,
) -> anyhow::Result<bool> {
    let n = conn.execute(
        "UPDATE jobs SET plan_json = ?4, progress_json = ?5
         WHERE job_id = ?1 AND run_id = ?2 AND lease_owner = ?3
           AND state IN ('queued', 'running')",
        params![run.job_id, run.run_id, run.owner, plan_json, progress_json],
    )?;
    Ok(n > 0)
}

/// Заменяет список частей задания.
pub fn save_parts(
    conn: &mut Connection,
    run: &JobRun,
    parts: &[PartRecord],
) -> anyhow::Result<bool> {
    let tx = write_tx(conn)?;
    if !is_current(&tx, run)? {
        return Ok(false);
    }
    tx.execute(
        "DELETE FROM job_parts WHERE job_id = ?1",
        params![run.job_id],
    )?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO job_parts (job_id, part_key, position, part_json) VALUES (?1, ?2, ?3, ?4)",
        )?;
        for p in parts {
            stmt.execute(params![run.job_id, p.part_key, p.position, p.part_json])?;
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
    run: &JobRun,
    rows: &[RowRecord],
    progress_json: &str,
) -> anyhow::Result<bool> {
    let job_id = run.job_id.as_str();
    let tx = write_tx(conn)?;
    if !is_current(&tx, run)? {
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
pub fn set_row_text(
    conn: &mut Connection,
    run: &JobRun,
    row_index: u32,
    header_json: Option<&str>,
    text_excerpt: Option<&str>,
    text_error: Option<&str>,
    progress_json: Option<&str>,
) -> anyhow::Result<bool> {
    let job_id = run.job_id.as_str();
    let tx = write_tx(conn)?;
    if !is_current(&tx, run)? {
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

/// Завершает задание: состояние, времена, отчёт, ошибка, итоговый ход;
/// аренда освобождается.
#[allow(clippy::too_many_arguments)]
pub fn finish_job(
    conn: &Connection,
    run: &JobRun,
    state: &str,
    finished_at: i64,
    expires_at: i64,
    report_json: Option<&str>,
    error_json: Option<&str>,
    progress_json: &str,
) -> anyhow::Result<bool> {
    let n = conn.execute(
        "UPDATE jobs SET state = ?4, finished_at = ?5, expires_at = ?6,
             report_json = ?7, error_json = ?8, progress_json = ?9,
             lease_owner = NULL, lease_until = NULL
         WHERE job_id = ?1 AND run_id = ?2 AND lease_owner = ?3
           AND state IN ('queued', 'running')",
        params![
            run.job_id,
            run.run_id,
            run.owner,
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

/// Отмена: задание в очереди или в работе становится `cancelled`, аренда
/// освобождается. У строк без текста и без причины в той же транзакции
/// записывается причина `text_reason` (если задана): текстов больше не будет.
/// `false` — задание уже завершено или его нет.
pub fn cancel_job(
    conn: &mut Connection,
    job_id: &str,
    finished_at: i64,
    expires_at: i64,
    text_reason: Option<&str>,
) -> anyhow::Result<bool> {
    let tx = write_tx(conn)?;
    let n = tx.execute(
        "UPDATE jobs SET state = 'cancelled', finished_at = ?2, expires_at = ?3,
             lease_owner = NULL, lease_until = NULL
         WHERE job_id = ?1 AND state IN ('queued', 'running')",
        params![job_id, finished_at, expires_at],
    )?;
    if n > 0
        && let Some(reason) = text_reason
    {
        tx.execute(
            "UPDATE job_rows SET text_error = ?2
             WHERE job_id = ?1 AND text_excerpt IS NULL AND text_error IS NULL",
            params![job_id, reason],
        )?;
    }
    tx.commit()?;
    Ok(n > 0)
}

/// Отчёт отменённого задания, построенный после отмены по сохранённым
/// страницам. Пишется один раз и только для того же исполнения.
pub fn save_cancel_report(
    conn: &Connection,
    job_id: &str,
    run_id: i64,
    report_json: &str,
    progress_json: &str,
) -> anyhow::Result<bool> {
    let n = conn.execute(
        "UPDATE jobs SET report_json = ?3, progress_json = ?4
         WHERE job_id = ?1 AND run_id = ?2 AND state = 'cancelled' AND report_json IS NULL",
        params![job_id, run_id, report_json, progress_json],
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

    fn run(id: &str, run_id: i64, owner: &str) -> JobRun {
        JobRun {
            job_id: id.into(),
            run_id,
            owner: owner.into(),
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

    fn lease(c: &Connection, id: &str) -> (Option<String>, Option<i64>) {
        c.query_row(
            "SELECT lease_owner, lease_until FROM jobs WHERE job_id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    }

    #[test]
    fn insert_is_idempotent_and_guarded() {
        let mut c = conn();
        assert!(insert_job(&mut c, &job("a", 1, "queued", 10), &[page("r", 1)]).unwrap());
        assert!(!insert_job(&mut c, &job("a", 2, "queued", 11), &[]).unwrap());
        assert_eq!(get_job(&c, "a").unwrap().unwrap().run_id, 1);
        assert_eq!(load_pages(&c, "a").unwrap().len(), 1);
        let me = run("a", 1, "A");
        // до захвата аренды исполнитель не пишет
        assert!(!put_page(&mut c, &me, &page("r", 2), "{}").unwrap());
        assert!(mark_running(&c, &me, 20, 100).unwrap());
        assert_eq!(get_job(&c, "a").unwrap().unwrap().started_at, Some(20));
        // чужой run_id не пишет
        assert!(!put_page(&mut c, &run("a", 2, "A"), &page("r", 2), "{}").unwrap());
        assert!(put_page(&mut c, &me, &page("r", 2), "{\"x\":1}").unwrap());
        assert_eq!(load_pages(&c, "a").unwrap().len(), 2);
        // отменённое задание исполнитель больше не пишет
        assert!(cancel_job(&mut c, "a", 30, 40, None).unwrap());
        assert!(!cancel_job(&mut c, "a", 30, 40, None).unwrap());
        assert_eq!(lease(&c, "a"), (None, None));
        assert!(!put_page(&mut c, &me, &page("r", 3), "{}").unwrap());
        assert!(!renew_lease(&c, &me, 500).unwrap());
        assert!(!finish_job(&c, &me, "done", 1, 2, None, None, "{}").unwrap());
    }

    #[test]
    fn lease_is_exclusive_until_it_expires() {
        let mut c = conn();
        insert_job(&mut c, &job("a", 1, "queued", 10), &[]).unwrap();
        let (a, b) = (run("a", 1, "A"), run("a", 1, "B"));
        assert_eq!(next_runnable(&c, "B", 50).unwrap().unwrap().job_id, "a");
        assert!(mark_running(&c, &a, 50, 100).unwrap());
        assert_eq!(lease(&c, "a"), (Some("A".into()), Some(100)));
        // аренда A действует: B задание не видит и не берёт
        assert!(next_runnable(&c, "B", 60).unwrap().is_none());
        assert!(!mark_running(&c, &b, 60, 110).unwrap());
        // свою аренду A берёт снова (обработчик перезапущен в том же процессе)
        assert!(next_runnable(&c, "A", 60).unwrap().is_some());
        // продление сдвигает срок
        assert!(renew_lease(&c, &a, 200).unwrap());
        assert!(!mark_running(&c, &b, 150, 250).unwrap());
        // аренда истекла (процесс A упал) — задание берёт B, A больше не пишет
        assert_eq!(next_runnable(&c, "B", 201).unwrap().unwrap().job_id, "a");
        assert!(mark_running(&c, &b, 201, 300).unwrap());
        assert_eq!(get_job(&c, "a").unwrap().unwrap().started_at, Some(50));
        assert!(!renew_lease(&c, &a, 400).unwrap());
        assert!(!update_progress(&c, &a, "{}").unwrap());
        assert!(!save_plan(&c, &a, "{}", "{}").unwrap());
        assert!(!save_parts(&mut c, &a, &[]).unwrap());
        assert!(!save_rows(&mut c, &a, &[row(0, "D1")], "{}").unwrap());
        assert!(!finish_job(&c, &a, "done", 1, 2, None, None, "{}").unwrap());
        assert!(save_rows(&mut c, &b, &[row(0, "D1")], "{}").unwrap());
        assert!(set_row_text(&mut c, &b, 0, None, Some("текст"), None, None).unwrap());
        assert!(!set_row_text(&mut c, &a, 0, None, None, Some("ошибка"), None).unwrap());
        // завершение освобождает аренду
        assert!(finish_job(&c, &b, "done", 1, 2, Some("{}"), None, "{}").unwrap());
        assert_eq!(lease(&c, "a"), (None, None));
        assert!(next_runnable(&c, "A", 1000).unwrap().is_none());
    }

    #[test]
    fn jobs_of_one_base_run_one_at_a_time() {
        let mut c = conn();
        insert_job(&mut c, &job("a", 1, "queued", 10), &[]).unwrap();
        insert_job(&mut c, &job("b", 2, "queued", 20), &[]).unwrap();
        assert!(mark_running(&c, &run("a", 1, "A"), 50, 100).unwrap());
        // пока A выполняет «a», B не берёт и «b»
        assert!(next_runnable(&c, "B", 60).unwrap().is_none());
        assert!(!mark_running(&c, &run("b", 2, "B"), 60, 160).unwrap());
        // сам A следующим возьмёт «b» (его текущее — «a», он его продолжит первым)
        assert_eq!(next_runnable(&c, "A", 60).unwrap().unwrap().job_id, "a");
        // аренда A истекла: B берёт сначала прерванное «a»
        assert_eq!(next_runnable(&c, "B", 101).unwrap().unwrap().job_id, "a");
        // отмена «a» освобождает очередь
        cancel_job(&mut c, "a", 102, 103, None).unwrap();
        assert_eq!(next_runnable(&c, "B", 60).unwrap().unwrap().job_id, "b");
    }

    #[test]
    fn cancel_marks_pending_texts_and_report_is_written_once() {
        let mut c = conn();
        insert_job(&mut c, &job("a", 1, "queued", 10), &[]).unwrap();
        let me = run("a", 1, "A");
        mark_running(&c, &me, 20, 100).unwrap();
        save_rows(
            &mut c,
            &me,
            &[row(0, "D1"), row(1, "D2"), row(2, "D3")],
            "{}",
        )
        .unwrap();
        set_row_text(&mut c, &me, 0, None, Some("текст"), None, None).unwrap();
        set_row_text(&mut c, &me, 1, None, None, Some("недоступен"), None).unwrap();
        // отчёт до отмены не пишется
        assert!(!save_cancel_report(&c, "a", 1, "{}", "{}").unwrap());
        assert!(cancel_job(&mut c, "a", 30, 40, Some("отменено")).unwrap());
        let rows = load_rows(&c, "a", 0, 10).unwrap();
        assert_eq!(rows[0].text_excerpt.as_deref(), Some("текст"));
        assert!(rows[0].text_error.is_none());
        assert_eq!(rows[1].text_error.as_deref(), Some("недоступен"));
        assert_eq!(rows[2].text_error.as_deref(), Some("отменено"));
        // чужое исполнение не пишет; отчёт пишется один раз
        assert!(!save_cancel_report(&c, "a", 2, "{}", "{}").unwrap());
        assert!(save_cancel_report(&c, "a", 1, "{\"r\":1}", "{}").unwrap());
        assert!(!save_cancel_report(&c, "a", 1, "{\"r\":2}", "{}").unwrap());
        assert_eq!(
            get_job(&c, "a").unwrap().unwrap().report_json.as_deref(),
            Some("{\"r\":1}")
        );
    }

    #[test]
    fn rows_keep_texts_for_same_doc() {
        let mut c = conn();
        insert_job(&mut c, &job("a", 1, "queued", 10), &[]).unwrap();
        let me = run("a", 1, "A");
        assert!(mark_running(&c, &me, 10, 100).unwrap());
        assert!(
            save_rows(
                &mut c,
                &me,
                &[row(0, "D1"), row(1, "D2"), row(2, "D3")],
                "{}"
            )
            .unwrap()
        );
        assert!(set_row_text(&mut c, &me, 0, Some("{}"), Some("текст"), None, None).unwrap());
        assert!(set_row_text(&mut c, &me, 1, None, None, Some("ошибка"), None).unwrap());
        // повтор отбора: строка 0 та же, строка 1 сменила документ, строки 2 больше нет
        assert!(save_rows(&mut c, &me, &[row(0, "D1"), row(1, "D9")], "{}").unwrap());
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
        assert_eq!(next_runnable(&c, "A", 0).unwrap().unwrap().job_id, "r1");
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
        insert_job(&mut c, &job("old", 1, "queued", 10), &[page("r", 1)]).unwrap();
        let me = run("old", 1, "A");
        mark_running(&c, &me, 10, 100).unwrap();
        save_rows(&mut c, &me, &[row(0, "D1")], "{}").unwrap();
        save_parts(
            &mut c,
            &me,
            &[PartRecord {
                part_key: "r".into(),
                position: 0,
                part_json: "{}".into(),
            }],
        )
        .unwrap();
        assert_eq!(load_parts(&c, "old").unwrap().len(), 1);
        finish_job(&c, &me, "done", 100, 200, Some("{}"), None, "{}").unwrap();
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
