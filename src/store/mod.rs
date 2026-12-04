//! Хранилище SQLite: кэш документов, справочник судов, задания, служебные значения.
//!
//! Принцип (architecture.md, 7; решение 3 из раздела 17): **сервер не ведёт
//! историю запросов и поисков.** На диск попадает только то, что не говорит,
//! кто и что искал, либо то, без чего нельзя продолжить начатую работу:
//!
//! - `documents` — сжатый HTML акта по паре «раздел, идентификатор», версия
//!   разбора и время получения; срок жизни и общий потолок размера;
//! - `courts` — названия судов, встреченные в выдачах, и число встреч;
//! - `meta` — версия схемы и служебные значения;
//! - таблицы заданий сбора выборки добавляются своей миграцией в [`schema`],
//!   а завершённые задания удаляются обработчиком, зарегистрированным через
//!   [`Store::add_cleanup_hook`].
//!
//! Текстов запросов, выдач обычного поиска и журнала вызовов здесь нет.
//!
//! Удалённое не остаётся на диске: соединение работает с `secure_delete = ON`
//! (освобождённое место затирается нулями), а журнал WAL, где лежат прежние
//! копии страниц, обнуляется контрольной точкой `TRUNCATE` при каждой очистке
//! ([`Store::evict_expired`]) и после удаления актов при выключенном кэше.
//!
//! Соединение одно и защищено мьютексом. Каждая операция выполняется в пуле
//! блокирующих задач `tokio` ([`Store::call`]) и не останавливает асинхронные
//! потоки. Время в базе — миллисекунды Unix, UTC ([`db_time`]).

mod courts;
mod documents;
pub mod jobs;
pub mod schema;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Context as _, bail};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension as _, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::domain::{DocRef, Section};

pub use courts::{CourtEntry, CourtSighting};
pub use documents::CachedDocument;

/// Источник текущего времени. В тестах подменяется, чтобы проверять сроки жизни.
pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Обработчик очистки: получает соединение и текущее время, возвращает число
/// удалённых записей. Вызывается из [`Store::evict_expired`].
pub type CleanupHook =
    Arc<dyn Fn(&mut Connection, DateTime<Utc>) -> anyhow::Result<u64> + Send + Sync>;

/// Сколько ждать, пока другой процесс держит блокировку файла.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Наименьший период обслуживания: чаще чистить незачем.
const MIN_MAINTENANCE_PERIOD: Duration = Duration::from_secs(1);

/// Ключ `meta` для номера базы ([`Store::instance_id`]).
const META_INSTANCE_ID: &str = "instance_id";

/// Время для столбцов базы: миллисекунды Unix.
pub fn db_time(t: DateTime<Utc>) -> i64 {
    t.timestamp_millis()
}

/// Обратное к [`db_time`]. Значение вне диапазона `chrono` даёт начало эпохи.
pub fn from_db_time(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or(DateTime::UNIX_EPOCH)
}

fn duration_ms(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

/// Счётчик из столбца INTEGER: отрицательное (испорченное) значение даёт 0.
fn to_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

/// Размер или счётчик для столбца INTEGER (SQLite хранит знаковые 64 бита).
fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// Мьютекс, отравленный паникой в другой операции, всё равно отдаётся:
/// незавершённая транзакция rusqlite откатывается при раскрутке стека.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Настройки хранилища.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreConfig {
    /// Срок жизни акта в кэше. По умолчанию 30 дней.
    pub doc_ttl: Duration,
    /// Потолок суммарного сжатого размера актов. По умолчанию 512 МиБ.
    pub doc_cache_max_bytes: u64,
    /// Включён ли кэш документов. Выключенный кэш ничего не пишет и не читает,
    /// а при открытии хранилища удаляет сохранённые ранее акты.
    pub doc_cache_enabled: bool,
    /// Сколько хранить завершённое задание. По умолчанию 24 часа. Само
    /// хранилище значение не применяет: его читает обработчик очистки заданий.
    pub job_retention: Duration,
}

impl Default for StoreConfig {
    fn default() -> Self {
        StoreConfig {
            doc_ttl: Duration::from_secs(30 * 24 * 60 * 60),
            doc_cache_max_bytes: 512 * 1024 * 1024,
            doc_cache_enabled: true,
            job_retention: Duration::from_secs(24 * 60 * 60),
        }
    }
}

/// Итог очистки.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct EvictStats {
    /// Удалено актов: с истёкшим сроком и сверх потолка размера.
    pub documents: u64,
    /// Удалено записей обработчиками очистки (задания и т. п.).
    pub hook_rows: u64,
    /// Сколько обработчиков завершились ошибкой (подробности — в журнале).
    pub hook_failures: u64,
}

/// Состояние хранилища для `sudact_status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreStats {
    /// Актов в кэше.
    pub documents: u64,
    /// Их общий сжатый размер, байт.
    pub documents_bytes: u64,
    /// Записей в справочнике судов.
    pub courts: u64,
    /// Версия схемы базы.
    pub schema_version: u32,
    /// Путь к файлу базы; пусто — хранилище в памяти.
    pub path: Option<String>,
    /// Включён ли кэш документов.
    pub doc_cache_enabled: bool,
}

/// Хранилище SQLite. Дешёво клонируется: все копии делят одно соединение.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

struct Inner {
    conn: Mutex<Connection>,
    cfg: StoreConfig,
    clock: Clock,
    path: Option<PathBuf>,
    hooks: Mutex<Vec<CleanupHook>>,
}

impl Inner {
    fn conn(&self) -> MutexGuard<'_, Connection> {
        lock(&self.conn)
    }
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.inner.path)
            .field("cfg", &self.inner.cfg)
            .finish_non_exhaustive()
    }
}

/// Открывает файл базы: создаёт каталог, включает журнал WAL.
fn open_file(path: &Path) -> anyhow::Result<Connection> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("не удалось создать каталог {}", dir.display()))?;
    }
    let conn = Connection::open(path)
        .with_context(|| format!("не удалось открыть базу {}", path.display()))?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    let mode: String = conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        tracing::warn!(mode, "SQLite не включил журнал WAL");
    }
    Ok(conn)
}

/// Переносит журнал WAL в файл базы и обрезает журнал до нуля: прежние копии
/// страниц с удалёнными строками не остаются в его хвосте. Если журнал занят
/// другим соединением, обнулит следующая очистка. Для базы в памяти ничего не
/// делает.
fn checkpoint_truncate(conn: &Connection) {
    match conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
        r.get::<_, i64>(0)
    }) {
        Ok(0) => {}
        Ok(_) => tracing::debug!("журнал WAL занят: обнулится при следующей очистке"),
        Err(e) => tracing::warn!(error = %e, "не удалось обнулить журнал WAL"),
    }
}

impl Store {
    /// Открывает хранилище: `None` — в памяти, иначе файл (каталог создаётся).
    /// Применяет недостающие миграции схемы.
    pub fn open(path: Option<&Path>, cfg: StoreConfig) -> anyhow::Result<Store> {
        Store::open_with_clock(path, cfg, Arc::new(Utc::now))
    }

    /// То же, что [`Store::open`], с подменённым источником времени.
    pub fn open_with_clock(
        path: Option<&Path>,
        cfg: StoreConfig,
        clock: Clock,
    ) -> anyhow::Result<Store> {
        let mut conn = match path {
            None => Connection::open_in_memory().context("не удалось открыть базу в памяти")?,
            Some(p) => open_file(p)?,
        };
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // secure_delete — до миграций: их удаления тоже затираются.
        conn.execute_batch(
            "PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL; PRAGMA secure_delete = ON;",
        )?;
        let version = schema::migrate(&mut conn)?;
        if !cfg.doc_cache_enabled {
            let removed = documents::clear(&conn)?;
            if removed > 0 {
                checkpoint_truncate(&conn);
                tracing::info!(removed, "кэш документов выключен: сохранённые акты удалены");
            }
        }
        tracing::debug!(
            schema_version = version,
            in_memory = path.is_none(),
            "хранилище открыто"
        );
        Ok(Store {
            inner: Arc::new(Inner {
                conn: Mutex::new(conn),
                cfg,
                clock,
                path: path.map(Path::to_path_buf),
                hooks: Mutex::new(Vec::new()),
            }),
        })
    }

    /// Текущее время по источнику хранилища.
    pub fn now(&self) -> DateTime<Utc> {
        (self.inner.clock)()
    }

    /// Настройки, с которыми открыто хранилище.
    pub fn config(&self) -> &StoreConfig {
        &self.inner.cfg
    }

    /// База в памяти: всё пропадает вместе с процессом.
    pub fn is_memory(&self) -> bool {
        self.inner.path.is_none()
    }

    /// Выполняет `f` в пуле блокирующих задач, без захвата соединения.
    async fn blocking<F, T>(&self, f: F) -> anyhow::Result<T>
    where
        F: FnOnce(&Inner) -> anyhow::Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || f(&inner))
            .await
            .map_err(|e| anyhow::anyhow!("операция с хранилищем прервалась: {e}"))?
    }

    /// Выполняет `f` с соединением в пуле блокирующих задач, удерживая мьютекс
    /// соединения. Через этот метод другие модули (задания) работают со своими
    /// таблицами.
    pub async fn call<F, T>(&self, f: F) -> anyhow::Result<T>
    where
        F: FnOnce(&mut Connection) -> anyhow::Result<T> + Send + 'static,
        T: Send + 'static,
    {
        self.blocking(move |inner| f(&mut inner.conn())).await
    }

    /// Граница срока жизни актов: всё, что получено раньше, устарело.
    fn doc_cutoff(&self, now: DateTime<Utc>) -> i64 {
        db_time(now).saturating_sub(duration_ms(self.inner.cfg.doc_ttl))
    }

    // ---- документы ----

    /// Акт из кэша. Устаревший удаляется, и возвращается `None`; повреждённый
    /// — тоже. При выключенном кэше всегда `None`.
    pub async fn get_document(&self, doc: &DocRef) -> anyhow::Result<Option<CachedDocument>> {
        if !self.inner.cfg.doc_cache_enabled {
            return Ok(None);
        }
        let doc = doc.clone();
        let cutoff = self.doc_cutoff(self.now());
        self.blocking(move |inner| {
            let Some(stored) = documents::load(&inner.conn(), &doc, cutoff)? else {
                return Ok(None);
            };
            // распаковка — без захвата соединения
            match documents::decompress(&stored.html_z) {
                Ok(html) => Ok(Some(CachedDocument {
                    html,
                    parser_version: stored.parser_version,
                    fetched_at: from_db_time(stored.fetched_at),
                })),
                Err(e) => {
                    tracing::warn!(error = %e, "повреждённый акт в кэше удалён");
                    documents::remove_version(&inner.conn(), &doc, stored.fetched_at)?;
                    Ok(None)
                }
            }
        })
        .await
    }

    /// Сохраняет акт сжатым. Держит общий размер кэша в пределах потолка,
    /// вытесняя акты с самым ранним временем получения. При выключенном кэше
    /// ничего не делает.
    pub async fn put_document(
        &self,
        doc: &DocRef,
        html: &str,
        parser_version: u32,
    ) -> anyhow::Result<()> {
        if !self.inner.cfg.doc_cache_enabled {
            return Ok(());
        }
        let doc = doc.clone();
        let html = html.to_owned();
        let now = db_time(self.now());
        let max_bytes = self.inner.cfg.doc_cache_max_bytes;
        self.blocking(move |inner| {
            // сжатие — без захвата соединения
            let html_z = documents::compress(&html)?;
            let evicted = documents::save(
                &mut inner.conn(),
                &doc,
                &html_z,
                parser_version,
                now,
                max_bytes,
            )?;
            if evicted > 0 {
                tracing::debug!(evicted, "акты вытеснены из кэша по потолку размера");
            }
            Ok(())
        })
        .await
    }

    /// Очистка: акты с истёкшим сроком и сверх потолка размера, затем все
    /// зарегистрированные обработчики. Ошибка обработчика не прерывает очистку:
    /// она пишется в журнал и учитывается в [`EvictStats::hook_failures`].
    /// В конце журнал WAL обнуляется — и после удалений этой очистки, и после
    /// удалений, сделанных с прошлой очистки другими операциями.
    pub async fn evict_expired(&self) -> anyhow::Result<EvictStats> {
        let now = self.now();
        let cutoff = self.doc_cutoff(now);
        let max_bytes = self.inner.cfg.doc_cache_max_bytes;
        let hooks = lock(&self.inner.hooks).clone();
        self.call(move |conn| {
            let mut stats = EvictStats {
                documents: documents::evict_expired(conn, cutoff)?
                    + documents::enforce_cap(conn, max_bytes, None)?,
                ..EvictStats::default()
            };
            for hook in &hooks {
                match hook(conn, now) {
                    Ok(n) => stats.hook_rows += n,
                    Err(e) => {
                        stats.hook_failures += 1;
                        tracing::warn!(error = %e, "обработчик очистки хранилища завершился ошибкой");
                    }
                }
            }
            checkpoint_truncate(conn);
            Ok(stats)
        })
        .await
    }

    /// Регистрирует обработчик очистки (например, удаление завершённых заданий).
    pub fn add_cleanup_hook(&self, hook: CleanupHook) {
        lock(&self.inner.hooks).push(hook);
    }

    // ---- справочник судов ----

    /// Учитывает встречи судов в выдаче раздела: запись по паре «раздел,
    /// название» создаётся или получает `seen + 1`; идентификатор страницы суда
    /// записывается, если стал известен. Время встречи не записывается.
    pub async fn record_courts(
        &self,
        section: Section,
        sightings: Vec<CourtSighting>,
    ) -> anyhow::Result<()> {
        if sightings.is_empty() {
            return Ok(());
        }
        self.call(move |conn| courts::record(conn, section, &sightings))
            .await
    }

    /// Ищет суды в справочнике. Сравнение без учёта регистра, «ё» = «е»;
    /// каждое слово запроса должно входить в название. Порядок — по числу
    /// встреч, затем по названию.
    pub async fn find_courts(
        &self,
        section: Option<Section>,
        query: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<CourtEntry>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let query = query.to_owned();
        self.call(move |conn| courts::find(conn, section, &query, limit))
            .await
    }

    // ---- служебные значения ----

    /// Служебное значение из `meta`.
    pub async fn get_meta(&self, key: &str) -> anyhow::Result<Option<String>> {
        let key = key.to_owned();
        self.call(move |conn| {
            Ok(conn
                .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
                    r.get(0)
                })
                .optional()?)
        })
        .await
    }

    /// Номер этой базы: случайный, создаётся при первом обращении и хранится
    /// в `meta`. У базы в файле он общий для всех процессов на ней, у базы в
    /// памяти — свой у процесса. По нему обслуживание выгрузок узнаёт
    /// выгрузки заданий своей базы (`export::JobTag`). О запросах не говорит
    /// ничего.
    pub async fn instance_id(&self) -> anyhow::Result<String> {
        let fresh = crate::export::random_hex(16)?;
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO NOTHING",
                params![META_INSTANCE_ID, fresh],
            )?;
            Ok(conn.query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![META_INSTANCE_ID],
                |r| r.get(0),
            )?)
        })
        .await
    }

    /// Записывает служебное значение. Версию схемы меняют только миграции.
    pub async fn set_meta(&self, key: &str, value: &str) -> anyhow::Result<()> {
        if key == schema::SCHEMA_VERSION_KEY {
            bail!("ключ {key} меняют только миграции схемы");
        }
        let key = key.to_owned();
        let value = value.to_owned();
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
            Ok(())
        })
        .await
    }

    /// Состояние хранилища.
    pub async fn stats(&self) -> anyhow::Result<StoreStats> {
        let path = self.inner.path.as_ref().map(|p| p.display().to_string());
        let doc_cache_enabled = self.inner.cfg.doc_cache_enabled;
        self.call(move |conn| {
            let (documents, documents_bytes) = documents::totals(conn)?;
            Ok(StoreStats {
                documents,
                documents_bytes,
                courts: courts::count(conn)?,
                schema_version: schema::current_version(conn)?,
                path,
                doc_cache_enabled,
            })
        })
        .await
    }

    /// Запускает периодическую очистку ([`Store::evict_expired`]): первый раз
    /// сразу, затем раз в `every` (не чаще раза в секунду). Задача работает,
    /// пока её не остановят через возвращённый `JoinHandle`.
    pub fn spawn_maintenance(&self, every: Duration) -> JoinHandle<()> {
        let store = self.clone();
        let period = every.max(MIN_MAINTENANCE_PERIOD);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(period);
            tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                match store.evict_expired().await {
                    Ok(s) if s == EvictStats::default() => {
                        tracing::debug!("очистка хранилища: удалять нечего");
                    }
                    Ok(s) => tracing::info!(
                        documents = s.documents,
                        hook_rows = s.hook_rows,
                        hook_failures = s.hook_failures,
                        "очистка хранилища"
                    ),
                    Err(e) => tracing::warn!(error = %e, "очистка хранилища не удалась"),
                }
            }
        })
    }
}
