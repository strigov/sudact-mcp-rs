//! Доставка выгрузки папкой на диске (stdio, команда `export`).
//!
//! Папка набора создаётся заново: если `<каталог>/<имя>` уже есть (папка или
//! файл), берётся `<имя>-2`, `<имя>-3`… Файлы пишутся только внутрь новой
//! папки и только новыми (`create_new`): чужие файлы не перезаписываются и не
//! удаляются. При сбое записи убираются только файлы и папки этого вызова.

use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use super::Bundle;

/// Сколько суффиксов пробовать, прежде чем отказаться.
const MAX_SUFFIX: u32 = 1000;

/// Абсолютный путь каталога (без обращения к диску).
pub fn absolute(dir: &Path) -> io::Result<PathBuf> {
    std::path::absolute(dir)
}

/// Создаёт новую папку набора в `root` и возвращает её путь и итоговое имя
/// набора (с суффиксом, если имя занято).
pub fn reserve(root: &Path, name: &str) -> io::Result<(PathBuf, String)> {
    let root = absolute(root)?;
    fs::create_dir_all(&root)?;
    for k in 1..=MAX_SUFFIX {
        let candidate = if k == 1 {
            name.to_string()
        } else {
            format!("{name}-{k}")
        };
        let dir = root.join(&candidate);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok((dir, candidate)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("занято {MAX_SUFFIX} вариантов имени «{name}»"),
    ))
}

/// Записывает файлы набора в папку, созданную [`reserve`]. При сбое
/// удаляются только файлы, записанные этим вызовом, и опустевшие папки.
pub fn write_into(dir: &Path, bundle: &Bundle) -> io::Result<()> {
    let mut created: Vec<PathBuf> = Vec::new();
    let r = write_files(dir, bundle, &mut created);
    if r.is_err() {
        for p in created.iter().rev() {
            if p.is_dir() {
                let _ = fs::remove_dir(p);
            } else {
                let _ = fs::remove_file(p);
            }
        }
        let _ = fs::remove_dir(dir);
    }
    r
}

fn write_files(dir: &Path, bundle: &Bundle, created: &mut Vec<PathBuf>) -> io::Result<()> {
    for f in &bundle.files {
        let path = safe_join(dir, &f.path)?;
        // Папки внутри набора (acts/) — по одной, чтобы знать, какие созданы здесь.
        let mut sub = dir.to_path_buf();
        let segs: Vec<&str> = f.path.split('/').collect();
        for seg in &segs[..segs.len().saturating_sub(1)] {
            sub.push(seg);
            match fs::create_dir(&sub) {
                Ok(()) => created.push(sub.clone()),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && sub.is_dir() => {}
                Err(e) => return Err(e),
            }
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        created.push(path);
        file.write_all(&f.bytes)?;
    }
    Ok(())
}

/// Путь файла набора внутри папки: только обычные сегменты `[A-Za-z0-9._-]`,
/// без `.` и `..`. Пути набор строит сам; проверка — страховка.
pub fn safe_join(dir: &Path, rel: &str) -> io::Result<PathBuf> {
    let ok = !rel.is_empty()
        && rel.split('/').all(|seg| {
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        });
    if !ok {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "недопустимый путь файла в наборе",
        ));
    }
    Ok(rel.split('/').fold(dir.to_path_buf(), |p, seg| p.join(seg)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::BundleFile;

    fn bundle() -> Bundle {
        Bundle {
            name: "n".into(),
            files: vec![
                BundleFile {
                    path: "README.md".into(),
                    bytes: b"readme".to_vec(),
                },
                BundleFile {
                    path: "acts/regular_AbCdEf12.md".into(),
                    bytes: b"act".to_vec(),
                },
            ],
        }
    }

    #[test]
    fn reserve_never_reuses_existing_names() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, na) = reserve(tmp.path(), "set").unwrap();
        assert_eq!(na, "set");
        fs::write(a.join("user.txt"), "мой файл").unwrap();
        // Файл с именем набора тоже занимает имя.
        fs::write(tmp.path().join("set-2"), "файл").unwrap();
        let (b, nb) = reserve(tmp.path(), "set").unwrap();
        assert_eq!(nb, "set-3");
        assert_ne!(a, b);
        assert_eq!(fs::read_to_string(a.join("user.txt")).unwrap(), "мой файл");
        assert_eq!(
            fs::read_to_string(tmp.path().join("set-2")).unwrap(),
            "файл"
        );
        write_into(&b, &bundle()).unwrap();
        assert_eq!(
            fs::read(b.join("acts/regular_AbCdEf12.md")).unwrap(),
            b"act"
        );
        assert!(a.is_absolute() && b.is_absolute());
    }

    #[test]
    fn unsafe_paths_are_rejected() {
        let d = Path::new("/tmp/x");
        for bad in ["", "../a", "a/../b", "/abs", "a//b", "a/./b", "a\\b", "a b"] {
            assert!(safe_join(d, bad).is_err(), "{bad}");
        }
        assert_eq!(
            safe_join(d, "acts/regular_x.md").unwrap(),
            Path::new("/tmp/x/acts/regular_x.md")
        );
        // Запись в непустую папку не перезаписывает существующий файл.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("b");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("README.md"), "чужой").unwrap();
        assert!(write_into(&dir, &bundle()).is_err());
        assert_eq!(fs::read_to_string(dir.join("README.md")).unwrap(), "чужой");
        // Сбой на втором файле: первый, записанный этим вызовом, убран.
        let dir = tmp.path().join("c");
        fs::create_dir_all(dir.join("acts")).unwrap();
        fs::write(dir.join("acts/regular_AbCdEf12.md"), "чужой акт").unwrap();
        assert!(write_into(&dir, &bundle()).is_err());
        assert!(!dir.join("README.md").exists());
        assert_eq!(
            fs::read_to_string(dir.join("acts/regular_AbCdEf12.md")).unwrap(),
            "чужой акт"
        );
    }
}
