//! Доставка выгрузки ссылками (HTTP): наборы под случайными токенами.
//!
//! Устройство каталога выгрузок (`<data-dir>/exports/` или временный каталог
//! процесса):
//!
//! ```text
//! <токен>/manifest.json   имя набора, сроки, перечень файлов с размерами
//! <токен>/files/…         файлы набора и bundle.zip
//! .tmp-<токен>/           набор во время записи; переименовывается целиком
//! ```
//!
//! Токен — 32 случайных байта (64 hex-знака): он и есть секрет ссылки,
//! авторизации у скачивания нет. Отдаются только файлы из перечня манифеста
//! (ни обход каталога, ни сам манифест недоступны); истёкший набор не
//! отдаётся и удаляется обслуживанием. Общий объём ограничен: при превышении
//! вытесняются самые старые наборы.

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

    /// Публикует набор и его архив под новым токеном. Набор пишется во
    /// временную папку и переименовывается целиком, манифест — последним;
    /// затем, если превышен потолок объёма, вытесняются старые наборы.
    pub fn publish(
        &self,
        bundle: &Bundle,
        zip: &[u8],
        now: DateTime<Utc>,
    ) -> io::Result<Published> {
        create_private_dir_all(&self.root)?;
        let token = random_hex(32)?;
        let staging = self.root.join(format!("{STAGING_PREFIX}{token}"));
        let r = self.write_staging(&staging, bundle, zip, now);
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

    fn write_staging(
        &self,
        staging: &Path,
        bundle: &Bundle,
        zip: &[u8],
        now: DateTime<Utc>,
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
        let ttl = chrono::Duration::from_std(self.ttl).unwrap_or(chrono::Duration::days(1));
        let expires_at = now + ttl;
        let manifest = Manifest {
            version: MANIFEST_VERSION,
            bundle: bundle.name.clone(),
            created_at: now,
            expires_at,
            files: listed,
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

    /// Обслуживание: удаляет истёкшие наборы, брошенные недописанные папки и
    /// папки токенов без читаемого манифеста, затем вытесняет старые наборы
    /// сверх потолка объёма. Чужие файлы в каталоге не трогает.
    pub fn cleanup(&self, now: DateTime<Utc>) -> io::Result<CleanupStats> {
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
        let (evicted, kept, bytes) = self.enforce_cap(None)?;
        stats.evicted = evicted;
        stats.kept = kept;
        stats.bytes = bytes;
        Ok(stats)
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
}
