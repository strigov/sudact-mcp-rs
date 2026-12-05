//! Доставка выгрузки ссылками (HTTP): наборы под случайными токенами.
//!
//! Устройство каталога выгрузок (`--export-dir`, иначе `<data-dir>/exports/`,
//! без каталога данных — [`temp_root`]):
//!
//! ```text
//! <токен>/manifest.json   имя набора, сроки, перечень файлов с размерами,
//!                         у выгрузки задания — его метка (JobTag)
//! <токен>/files/…         файлы набора и bundle.zip
//! .tmp-<токен>/           набор во время записи; переименовывается целиком
//! ```
//!
//! Токен — 32 случайных байта (64 hex-знака): он и есть секрет ссылки,
//! авторизации у скачивания нет. Отдаются только файлы из перечня манифеста
//! (ни обход каталога, ни сам манифест недоступны); истёкший набор не
//! отдаётся и удаляется обслуживанием. Общий объём ограничен: при превышении
//! вытесняются самые старые наборы.
//!
//! Выгрузка задания несёт его параметры (текст запроса), поэтому живёт не
//! дольше задания (architecture.md, 7): срок ссылки — не позже удаления
//! задания ([`JobBound`]), а набор удалённого или пересозданного задания
//! удаляется обслуживанием по метке задания ([`LiveJobs`]).

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::bundle::ZIP_FILE;
use super::files::safe_join;
use super::{Bundle, random_hex};

/// Имя манифеста набора.
const MANIFEST: &str = "manifest.json";

/// Папка файлов набора внутри папки токена.
const FILES: &str = "files";

/// Начало имени папки набора во время записи.
const STAGING_PREFIX: &str = ".tmp-";

/// Через сколько недописанная папка считается брошенной.
const STAGING_STALE: Duration = Duration::from_secs(60 * 60);

/// Предел размера манифеста при чтении.
const MANIFEST_MAX_BYTES: u64 = 1024 * 1024;

/// Версия формата манифеста.
const MANIFEST_VERSION: u32 = 1;

/// Имя каталога выгрузок по ссылке во временном каталоге системы.
pub const TEMP_ROOT_NAME: &str = "sudact-mcp-rs-exports";

/// Каталог выгрузок по ссылке, когда не заданы ни `--export-dir`, ни
/// `--data-dir`: постоянное имя во временном каталоге системы, чтобы
/// обслуживание после перезапуска нашло и удалило наборы прежнего процесса.
/// Перед работой его проверяет [`prepare_private_root`].
pub fn temp_root() -> PathBuf {
    std::env::temp_dir().join(TEMP_ROOT_NAME)
}

/// Готовит каталог выгрузок с предсказуемым именем в общем временном
/// каталоге: создаёт его доступным только владельцу, а существующий
/// проверяет — это каталог (не символическая ссылка), он принадлежит
/// пользователю процесса и закрыт для остальных. Иначе — ошибка: чужой или
/// открытый каталог с этим именем выдал бы выгрузки другим пользователям.
pub fn prepare_private_root(dir: &Path) -> io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    match b.create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let md = fs::symlink_metadata(dir)?;
    if !md.file_type().is_dir() {
        return Err(io::Error::other(
            "это не каталог (или символическая ссылка)",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if md.mode() & 0o077 != 0 {
            return Err(io::Error::other(format!(
                "каталог доступен не только владельцу (права {:o})",
                md.mode() & 0o777
            )));
        }
        // Пользователь процесса — владелец пробного файла.
        let probe = dir.join(format!(".probe-{}", random_hex(8)?));
        let f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)?;
        let uid = f.metadata().map(|m| m.uid());
        drop(f);
        let _ = fs::remove_file(&probe);
        if uid? != md.uid() {
            return Err(io::Error::other("каталог принадлежит другому пользователю"));
        }
    }
    Ok(())
}

/// Метка задания выборки в манифесте выгрузки задания.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct JobTag {
    /// Номер хранилища заданий (`Store::instance_id`): у базы в файле —
    /// общий для процессов на ней, у базы в памяти — свой у процесса.
    pub store: String,
    /// Хэш номера задания и номера его исполнения
    /// (`sampling::export_key`): ни запроса, ни номера задания по нему не
    /// узнать; у пересозданного задания метка другая.
    pub key: String,
}

/// Выгрузка задания: чья она и позже какого момента ей не жить.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobBound {
    pub tag: JobTag,
    /// Когда задание удалится: у завершённого — его `expires_at`, у
    /// выполняемого — сейчас плюс срок хранения (раньше оно не удалится).
    pub not_after: DateTime<Utc>,
}

/// Задания хранилища `store`, существовавшие на момент `as_of`. Выгрузка
/// задания этого хранилища, созданная раньше `as_of`, чьей метки среди
/// `keys` нет, — выгрузка удалённого или пересозданного задания.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveJobs {
    pub store: String,
    pub keys: HashSet<String>,
    /// Момент до чтения заданий: выгрузки, созданные позже, не трогаются.
    pub as_of: DateTime<Utc>,
}

/// Каталог выгрузок по ссылке и его пределы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkStore {
    root: PathBuf,
    public_base: Option<String>,
    ttl: Duration,
    cap_bytes: u64,
}

/// Опубликованный набор.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    pub token: String,
    pub expires_at: DateTime<Utc>,
}

/// Файл для ответа на скачивание.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Served {
    pub file: PathBuf,
    pub size: u64,
    pub content_type: &'static str,
    /// Имя файла для `Content-Disposition: attachment` (архив).
    pub attachment: Option<String>,
}

/// Итог обслуживания каталога.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CleanupStats {
    /// Удалено истёкших и брошенных наборов.
    pub expired: u32,
    /// Удалено выгрузок удалённых или пересозданных заданий.
    pub orphaned: u32,
    /// Вытеснено ради потолка объёма.
    pub evicted: u32,
    /// Осталось наборов.
    pub kept: u32,
    /// Их общий объём в байтах.
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Manifest {
    version: u32,
    bundle: String,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    files: Vec<ManifestFile>,
    /// Выгрузка задания: его метка.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    job: Option<JobTag>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManifestFile {
    path: String,
    size: u64,
}

impl Manifest {
    fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    /// Выгрузка задания, которого среди `live` уже нет.
    fn orphan_of(&self, live: &LiveJobs) -> bool {
        self.job.as_ref().is_some_and(|t| {
            t.store == live.store && !live.keys.contains(&t.key) && self.created_at < live.as_of
        })
    }
}

/// Токен ссылки: ровно 64 строчных шестнадцатеричных знака.
pub fn valid_token(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Тип содержимого по расширению файла набора.
fn content_type(path: &str) -> Option<&'static str> {
    let ext = path.rsplit_once('.').map(|(_, e)| e)?;
    Some(match ext {
        "md" => "text/markdown; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "zip" => "application/zip",
        _ => return None,
    })
}

/// Создаёт каталог, доступный только владельцу (на Unix).
fn create_private_dir_all(dir: &Path) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    f.write_all(bytes)
}

fn read_manifest(dir: &Path) -> Option<Manifest> {
    let f = fs::File::open(dir.join(MANIFEST)).ok()?;
    let mut s = String::new();
    f.take(MANIFEST_MAX_BYTES).read_to_string(&mut s).ok()?;
    serde_json::from_str::<Manifest>(&s)
        .ok()
        .filter(|m| m.version == MANIFEST_VERSION)
}

impl LinkStore {
    /// `public_base` — внешний адрес сервера (`https://имя`); без него
    /// выгрузка по ссылке отказывает с объяснением.
    pub fn new(
        root: PathBuf,
        public_base: Option<String>,
        ttl: Duration,
        cap_bytes: u64,
    ) -> LinkStore {
        LinkStore {
            root,
            public_base: public_base
                .map(|b| b.trim().trim_end_matches('/').to_string())
                .filter(|b| !b.is_empty()),
            ttl,
            cap_bytes,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn public_base(&self) -> Option<&str> {
        self.public_base.as_deref()
    }

    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Ссылка на файл набора; без публичного адреса — `None`.
    pub fn url(&self, token: &str, path: &str) -> Option<String> {
        self.public_base
            .as_ref()
            .map(|b| format!("{b}/x/{token}/{path}"))
    }

    /// Публикует набор и его архив под новым токеном (см. [`Self::publish_for`]).
    pub fn publish(
        &self,
        bundle: &Bundle,
        zip: &[u8],
        now: DateTime<Utc>,
    ) -> io::Result<Published> {
        self.publish_for(bundle, zip, now, None)
    }

    /// Публикует набор и его архив под новым токеном. Набор пишется во
    /// временную папку и переименовывается целиком, манифест — последним;
    /// затем, если превышен потолок объёма, вытесняются старые наборы.
    /// Срок — `now` плюс срок выгрузки; у выгрузки задания (`job`) — не позже
    /// удаления задания, и в манифест пишется его метка. Срок, уже
    /// истёкший к `now`, — ошибка `InvalidInput`: такой набор не отдавался бы.
    pub fn publish_for(
        &self,
        bundle: &Bundle,
        zip: &[u8],
        now: DateTime<Utc>,
        job: Option<&JobBound>,
    ) -> io::Result<Published> {
        let expires_at = self.expires_at(now, job);
        if expires_at <= now {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "срок выгрузки задания истёк",
            ));
        }
        create_private_dir_all(&self.root)?;
        let token = random_hex(32)?;
        let staging = self.root.join(format!("{STAGING_PREFIX}{token}"));
        let r = self.write_staging(
            &staging,
            bundle,
            zip,
            now,
            expires_at,
            job.map(|j| j.tag.clone()),
        );
        let expires_at = match r {
            Ok(e) => e,
            Err(e) => {
                let _ = fs::remove_dir_all(&staging);
                return Err(e);
            }
        };
        if let Err(e) = fs::rename(&staging, self.root.join(&token)) {
            let _ = fs::remove_dir_all(&staging);
            return Err(e);
        }
        if let Err(e) = self.enforce_cap(Some(&token)) {
            tracing::warn!(error = %e, "выгрузки: потолок объёма не проверен");
        }
        Ok(Published { token, expires_at })
    }

    /// До какого момента действует набор, опубликованный в `now`: срок
    /// выгрузки, у выгрузки задания — не позже удаления задания.
    pub fn expires_at(&self, now: DateTime<Utc>, job: Option<&JobBound>) -> DateTime<Utc> {
        let ttl = chrono::Duration::from_std(self.ttl).unwrap_or(chrono::Duration::days(1));
        let by_ttl = now + ttl;
        match job {
            Some(j) => by_ttl.min(j.not_after),
            None => by_ttl,
        }
    }

    fn write_staging(
        &self,
        staging: &Path,
        bundle: &Bundle,
        zip: &[u8],
        now: DateTime<Utc>,
        expires_at: DateTime<Utc>,
        job: Option<JobTag>,
    ) -> io::Result<DateTime<Utc>> {
        fs::create_dir(staging)?;
        let files_dir = staging.join(FILES);
        fs::create_dir(&files_dir)?;
        let mut listed = Vec::with_capacity(bundle.files.len() + 1);
        let all = bundle
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.bytes.as_slice()))
            .chain(std::iter::once((ZIP_FILE, zip)));
        for (path, bytes) in all {
            let target = safe_join(&files_dir, path)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            write_new(&target, bytes)?;
            listed.push(ManifestFile {
                path: path.to_string(),
                size: bytes.len() as u64,
            });
        }
        let manifest = Manifest {
            version: MANIFEST_VERSION,
            bundle: bundle.name.clone(),
            created_at: now,
            expires_at,
            files: listed,
            job,
        };
        let json = serde_json::to_vec(&manifest).map_err(io::Error::other)?;
        write_new(&staging.join(MANIFEST), &json)?;
        Ok(expires_at)
    }

    /// Файл для скачивания: токен действующий, путь — из перечня манифеста.
    /// Иначе `None` (неизвестный и истёкший токен, чужой путь неотличимы).
    pub fn resolve(&self, token: &str, path: &str, now: DateTime<Utc>) -> Option<Served> {
        if !valid_token(token) {
            return None;
        }
        let dir = self.root.join(token);
        let m = read_manifest(&dir)?;
        if m.expires_at <= now {
            return None;
        }
        let entry = m.files.iter().find(|f| f.path == path)?;
        let content_type = content_type(&entry.path)?;
        let file = safe_join(&dir.join(FILES), &entry.path).ok()?;
        let size = fs::metadata(&file).ok().filter(|md| md.is_file())?.len();
        let attachment = (entry.path == ZIP_FILE).then(|| format!("{}.zip", m.bundle));
        Some(Served {
            file,
            size,
            content_type,
            attachment,
        })
    }

    /// Обслуживание без сведений о заданиях (см. [`Self::cleanup_with`]).
    pub fn cleanup(&self, now: DateTime<Utc>) -> io::Result<CleanupStats> {
        self.cleanup_with(now, None)
    }

    /// Обслуживание: удаляет истёкшие наборы, брошенные недописанные папки и
    /// папки токенов без читаемого манифеста, с `live` — выгрузки удалённых
    /// и пересозданных заданий ([`Self::drop_orphans`]), затем вытесняет
    /// старые наборы сверх потолка объёма. Чужие файлы в каталоге не трогает.
    pub fn cleanup_with(
        &self,
        now: DateTime<Utc>,
        live: Option<&LiveJobs>,
    ) -> io::Result<CleanupStats> {
        let mut stats = CleanupStats::default();
        let entries = match fs::read_dir(&self.root) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(stats),
            Err(e) => return Err(e),
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            if let Some(token) = name.strip_prefix(STAGING_PREFIX) {
                let stale = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age >= STAGING_STALE);
                if valid_token(token) && stale && fs::remove_dir_all(&path).is_ok() {
                    stats.expired += 1;
                }
                continue;
            }
            if !valid_token(&name) {
                continue;
            }
            let expired = read_manifest(&path).is_none_or(|m| m.expires_at <= now);
            if expired && fs::remove_dir_all(&path).is_ok() {
                stats.expired += 1;
            }
        }
        if let Some(live) = live {
            stats.orphaned = self.drop_orphans(live)?;
        }
        let (evicted, kept, bytes) = self.enforce_cap(None)?;
        stats.evicted = evicted;
        stats.kept = kept;
        stats.bytes = bytes;
        Ok(stats)
    }

    /// Удаляет выгрузки заданий хранилища `live.store`, созданные раньше
    /// `live.as_of`, чьих заданий среди `live.keys` нет: задание удалено
    /// (`jobs delete`, истёк срок) или пересоздано (`fresh: true`), и его
    /// параметры не должны его пережить. Возвращает число удалённых.
    pub fn drop_orphans(&self, live: &LiveJobs) -> io::Result<u32> {
        let entries = match fs::read_dir(&self.root) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e),
        };
        let mut n = 0;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !valid_token(&name) || !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let path = entry.path();
            let orphan = read_manifest(&path).is_some_and(|m| m.orphan_of(live));
            if orphan && fs::remove_dir_all(&path).is_ok() {
                n += 1;
            }
        }
        Ok(n)
    }

    /// Вытесняет самые старые наборы, пока общий объём больше потолка.
    /// `keep` — только что опубликованный набор: он не вытесняется.
    /// Возвращает: вытеснено, осталось, объём оставшихся.
    fn enforce_cap(&self, keep: Option<&str>) -> io::Result<(u32, u32, u64)> {
        let mut sets: Vec<(DateTime<Utc>, String, u64)> = Vec::new();
        for entry in fs::read_dir(&self.root)?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !valid_token(&name) {
                continue;
            }
            if let Some(m) = read_manifest(&entry.path()) {
                sets.push((m.created_at, name, m.bytes()));
            }
        }
        sets.sort();
        let mut total: u64 = sets.iter().map(|(_, _, b)| *b).sum();
        let mut evicted = 0u32;
        let mut kept = sets.len();
        for (_, name, bytes) in &sets {
            if total <= self.cap_bytes {
                break;
            }
            if keep == Some(name.as_str()) {
                continue;
            }
            if fs::remove_dir_all(self.root.join(name)).is_ok() {
                total = total.saturating_sub(*bytes);
                evicted += 1;
                kept -= 1;
            }
        }
        Ok((evicted, u32::try_from(kept).unwrap_or(u32::MAX), total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::BundleFile;
    use chrono::TimeZone;

    fn bundle(size: usize) -> Bundle {
        Bundle {
            name: "set".into(),
            files: vec![
                BundleFile {
                    path: "README.md".into(),
                    bytes: vec![b'r'; size],
                },
                BundleFile {
                    path: "acts/regular_AbCdEf12.md".into(),
                    bytes: b"act".to_vec(),
                },
            ],
        }
    }

    fn t(h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 2, h, 0, 0).unwrap()
    }

    #[test]
    fn publish_resolve_and_expire() {
        let tmp = tempfile::tempdir().unwrap();
        let store = LinkStore::new(
            tmp.path().join("exports"),
            Some("https://mcp.example.org/".into()),
            Duration::from_secs(3600),
            1 << 20,
        );
        assert_eq!(store.public_base(), Some("https://mcp.example.org"));
        let p = store.publish(&bundle(10), b"zipdata", t(10)).unwrap();
        assert!(valid_token(&p.token));
        assert_eq!(p.expires_at, t(11));
        assert_eq!(
            store.url(&p.token, "index.md").unwrap(),
            format!("https://mcp.example.org/x/{}/index.md", p.token)
        );
        let s = store.resolve(&p.token, "bundle.zip", t(10)).unwrap();
        assert_eq!(s.content_type, "application/zip");
        assert_eq!(s.attachment.as_deref(), Some("set.zip"));
        assert_eq!(s.size, 7);
        let s = store
            .resolve(&p.token, "acts/regular_AbCdEf12.md", t(10))
            .unwrap();
        assert_eq!(s.content_type, "text/markdown; charset=utf-8");
        assert_eq!(fs::read(&s.file).unwrap(), b"act");
        for bad in [
            "manifest.json",
            "../manifest.json",
            "files/README.md",
            "acts",
            "acts/../README.md",
            "",
        ] {
            assert!(store.resolve(&p.token, bad, t(10)).is_none(), "{bad}");
        }
        assert!(store.resolve(&"0".repeat(64), "README.md", t(10)).is_none());
        assert!(store.resolve("../x", "README.md", t(10)).is_none());
        assert!(
            store
                .resolve(&p.token.to_uppercase(), "README.md", t(10))
                .is_none()
        );
        // Истёкший набор не отдаётся и удаляется обслуживанием.
        assert!(store.resolve(&p.token, "README.md", t(11)).is_none());
        let st = store.cleanup(t(10)).unwrap();
        assert_eq!((st.expired, st.kept), (0, 1));
        let st = store.cleanup(t(12)).unwrap();
        assert_eq!((st.expired, st.kept), (1, 0));
        assert!(!store.root().join(&p.token).exists());
    }

    #[test]
    fn cap_evicts_oldest_but_never_the_new_set() {
        let tmp = tempfile::tempdir().unwrap();
        let store = LinkStore::new(
            tmp.path().to_path_buf(),
            None,
            Duration::from_secs(3600),
            250,
        );
        // Чужой файл в каталоге не трогается.
        fs::write(tmp.path().join("note.txt"), "x").unwrap();
        let a = store.publish(&bundle(100), b"z", t(1)).unwrap();
        let b = store.publish(&bundle(100), b"z", t(2)).unwrap();
        assert!(store.root().join(&a.token).exists());
        let c = store.publish(&bundle(100), b"z", t(3)).unwrap();
        assert!(!store.root().join(&a.token).exists(), "старейший вытеснен");
        assert!(store.root().join(&b.token).exists());
        assert!(store.root().join(&c.token).exists());
        // Набор больше потолка сам по себе остаётся.
        let d = store.publish(&bundle(1000), b"z", t(4)).unwrap();
        assert!(store.root().join(&d.token).exists());
        assert!(!store.root().join(&b.token).exists());
        assert!(!store.root().join(&c.token).exists());
        assert!(tmp.path().join("note.txt").exists());
        assert!(store.url(&d.token, "README.md").is_none());
    }

    fn tag(store: &str, key: &str) -> JobTag {
        JobTag {
            store: store.into(),
            key: key.into(),
        }
    }

    /// Выгрузка задания живёт не дольше задания: срок — не позже удаления
    /// задания, набор удалённого или пересозданного задания удаляется.
    #[test]
    fn job_sets_never_outlive_their_job() {
        let tmp = tempfile::tempdir().unwrap();
        let store = LinkStore::new(
            tmp.path().to_path_buf(),
            None,
            Duration::from_secs(48 * 3600),
            1 << 20,
        );
        let bound = |key: &str, not_after| JobBound {
            tag: tag("db1", key),
            not_after,
        };
        // Задание удалится через 3 ч — ссылка не дольше, а не 48 ч.
        let a = store
            .publish_for(&bundle(1), b"z", t(10), Some(&bound("k1", t(13))))
            .unwrap();
        assert_eq!(a.expires_at, t(13));
        assert!(store.resolve(&a.token, "README.md", t(12)).is_some());
        assert!(store.resolve(&a.token, "README.md", t(13)).is_none());
        // Срок задания позже срока выгрузки — действует срок выгрузки.
        let b = store
            .publish_for(
                &bundle(1),
                b"z",
                t(10),
                Some(&bound("k2", t(23) + chrono::Duration::days(5))),
            )
            .unwrap();
        assert_eq!(b.expires_at, t(10) + chrono::Duration::hours(48));
        // Задание уже удалилось — набор не публикуется.
        let e = store
            .publish_for(&bundle(1), b"z", t(10), Some(&bound("k3", t(10))))
            .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        let plain = store.publish(&bundle(1), b"z", t(10)).unwrap();
        let other_db = store
            .publish_for(
                &bundle(1),
                b"z",
                t(10),
                Some(&JobBound {
                    tag: tag("db2", "k1"),
                    not_after: t(20),
                }),
            )
            .unwrap();
        let late = store
            .publish_for(&bundle(1), b"z", t(12), Some(&bound("k1", t(20))))
            .unwrap();

        // Задание k1 удалено к 11:00: его набор, созданный раньше, удаляется;
        // набор k2, набор не задания, набор другой базы и набор, созданный
        // после чтения заданий, остаются.
        let live = LiveJobs {
            store: "db1".into(),
            keys: ["k2".to_string()].into_iter().collect(),
            as_of: t(11),
        };
        let st = store.cleanup_with(t(11), Some(&live)).unwrap();
        assert_eq!((st.expired, st.orphaned), (0, 1));
        assert!(!store.root().join(&a.token).exists());
        for p in [&b, &plain, &other_db, &late] {
            assert!(store.root().join(&p.token).exists());
        }
        // Без сведений о заданиях — только сроки.
        assert_eq!(store.cleanup(t(11)).unwrap().orphaned, 0);
        // Все задания базы db1 пропали (база в памяти при остановке).
        let none = LiveJobs {
            store: "db1".into(),
            keys: HashSet::new(),
            as_of: t(13),
        };
        assert_eq!(store.drop_orphans(&none).unwrap(), 2);
        assert!(!store.root().join(&b.token).exists());
        assert!(!store.root().join(&late.token).exists());
        assert!(store.root().join(&plain.token).exists());
        assert!(store.root().join(&other_db.token).exists());
        // Каталога нет — удалять нечего.
        let empty = LinkStore::new(tmp.path().join("nope"), None, Duration::from_secs(1), 1);
        assert_eq!(empty.drop_orphans(&none).unwrap(), 0);
    }

    #[test]
    fn temp_root_is_fixed_and_private() {
        assert_eq!(temp_root(), temp_root());
        assert!(temp_root().ends_with(TEMP_ROOT_NAME));
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("exports");
        prepare_private_root(&dir).unwrap();
        prepare_private_root(&dir).unwrap();
        assert!(dir.is_dir());
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            0,
            "пробный файл удалён"
        );
        // Файл на месте каталога — ошибка.
        let file = tmp.path().join("file");
        fs::write(&file, "x").unwrap();
        assert!(prepare_private_root(&file).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let md = fs::metadata(&dir).unwrap();
            assert_eq!(md.permissions().mode() & 0o777, 0o700);
            // Открытый для других каталог и символическая ссылка — ошибка.
            let open = tmp.path().join("open");
            fs::create_dir(&open).unwrap();
            fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(prepare_private_root(&open).is_err());
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(&dir, &link).unwrap();
            assert!(prepare_private_root(&link).is_err());
        }
    }
}
