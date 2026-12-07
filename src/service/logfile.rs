//! Файл журнала службы с ротацией по размеру.
//!
//! Под автозапуском stderr некуда смотреть: launchd без `StandardErrorPath`
//! его теряет, у задачи Планировщика Windows его нет. Поэтому `service run`
//! пишет журнал в `<каталог данных>/logs/server.log`. Файл растёт не дальше
//! предела: тогда он переименовывается в `server.log.1` (прежний `.1`
//! заменяется), и запись продолжается в новый файл.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Предел размера файла журнала, байт.
pub const DEFAULT_LIMIT: u64 = 5 * 1024 * 1024;

/// Файл журнала, который сам уходит в `.1` при достижении предела.
pub struct RotatingFile {
    path: PathBuf,
    file: Option<File>,
    size: u64,
    limit: u64,
}

impl RotatingFile {
    /// Открывает файл для дописывания; каталог создаётся. Если файл уже не
    /// меньше предела, сначала ротация.
    pub fn open(path: &Path, limit: u64) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut me = RotatingFile {
            path: path.to_path_buf(),
            file: None,
            size: 0,
            limit: limit.max(1),
        };
        let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if size < me.limit {
            me.file = Some(append(path)?);
            me.size = size;
        } else if me.rotate().is_err() && me.file.is_none() {
            // Не вышло ни переименовать, ни открыть заново.
            me.file = Some(append(path)?);
            me.size = me.limit / 2;
        }
        Ok(me)
    }

    /// Имя предыдущего файла: `server.log.1`.
    pub fn previous(path: &Path) -> PathBuf {
        let mut s = path.as_os_str().to_owned();
        s.push(".1");
        PathBuf::from(s)
    }

    /// Переименовывает файл в `.1` и открывает новый. При ошибке
    /// переименования файл открывается заново на дописывание, а следующая
    /// попытка будет через половину предела: запись не теряется.
    fn rotate(&mut self) -> io::Result<()> {
        // Windows не переименовывает открытый файл: сначала закрыть.
        self.file = None;
        let prev = Self::previous(&self.path);
        match fs::rename(&self.path, &prev) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                if let Ok(f) = append(&self.path) {
                    self.file = Some(f);
                    self.size = self.limit / 2;
                }
                return Err(e);
            }
        }
        self.file = Some(append(&self.path)?);
        self.size = 0;
        Ok(())
    }
}

fn append(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

impl Write for RotatingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.size > 0 && self.size.saturating_add(buf.len() as u64) > self.limit {
            // Не вышло — пишем в прежний файл, если он снова открыт.
            if let Err(e) = self.rotate()
                && self.file.is_none()
            {
                return Err(e);
            }
        }
        let f = match self.file.as_mut() {
            Some(f) => f,
            None => {
                self.file = Some(append(&self.path)?);
                self.file.as_mut().expect("только что открыт")
            }
        };
        let n = f.write(buf)?;
        self.size = self.size.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.file.as_mut() {
            Some(f) => f.flush(),
            None => Ok(()),
        }
    }
}

/// Последние `n` строк файла (для `service status`); пусто, если файла нет.
pub fn tail(path: &Path, n: usize) -> Vec<String> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_writing_when_rotation_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.log");
        // `server.log.1` — непустой каталог: переименование не удаётся.
        let prev = RotatingFile::previous(&path);
        fs::create_dir_all(prev.join("x")).unwrap();
        fs::write(&path, "0123456789\n").unwrap();
        let mut f = RotatingFile::open(&path, 10).unwrap();
        f.write_all(b"abcdefgh\n").unwrap();
        f.write_all(b"ABCDEFGH\n").unwrap();
        f.flush().unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "0123456789\nabcdefgh\nABCDEFGH\n"
        );
    }

    #[test]
    fn rotates_at_limit_and_keeps_one_previous() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs").join("server.log");
        let mut f = RotatingFile::open(&path, 10).unwrap();
        f.write_all(b"12345678\n").unwrap();
        f.write_all(b"abcdefgh\n").unwrap();
        f.write_all(b"ABCDEFGH\n").unwrap();
        f.flush().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "ABCDEFGH\n");
        assert_eq!(
            fs::read_to_string(RotatingFile::previous(&path)).unwrap(),
            "abcdefgh\n"
        );
    }

    #[test]
    fn appends_and_rotates_oversized_file_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.log");
        fs::write(&path, "старое\n").unwrap();
        let mut f = RotatingFile::open(&path, 1000).unwrap();
        f.write_all(b"new\n").unwrap();
        drop(f);
        assert_eq!(fs::read_to_string(&path).unwrap(), "старое\nnew\n");

        let f = RotatingFile::open(&path, 5).unwrap();
        drop(f);
        assert_eq!(fs::read_to_string(&path).unwrap(), "");
        assert_eq!(
            fs::read_to_string(RotatingFile::previous(&path)).unwrap(),
            "старое\nnew\n"
        );
        assert_eq!(tail(&RotatingFile::previous(&path), 1), vec!["new"]);
        assert!(tail(&dir.path().join("нет"), 3).is_empty());
    }
}
