//! Локальный HTTP-режим для туннеля (architecture.md, 12.5): секрет пути в
//! каталоге данных и ссылка для коннектора.
//!
//! Сервер слушает только петлевой адрес; наружу его выводит туннель, который
//! пользователь выбирает и запускает сам. Ссылка коннектора —
//! `<адрес туннеля>/c/<секрет>/mcp`. Секрет создаётся при первом включении и
//! дальше не меняется: иначе коннектор в claude.ai или ChatGPT пришлось бы
//! добавлять заново после каждого запуска.

use std::fs;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::Path;

use super::auth::validate_secret;

/// Имя файла секрета в каталоге данных.
pub const SECRET_FILE: &str = "local-http-secret";

/// Секрет пути из каталога данных; если файла нет — создаёт новый
/// (32 случайных байта, файл доступен только владельцу).
pub fn load_or_create_secret(data_dir: &Path) -> io::Result<String> {
    let path = data_dir.join(SECRET_FILE);
    match fs::read_to_string(&path) {
        Ok(s) => {
            let s = s.trim().to_string();
            validate_secret(&s).map_err(|e| {
                io::Error::other(format!(
                    "{}: {e}; удалите файл, и сервер создаст новый секрет",
                    path.display()
                ))
            })?;
            return Ok(s);
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    fs::create_dir_all(data_dir)?;
    let secret = crate::export::random_hex(32)?;
    // Секрет появляется под своим именем только целиком: сначала закрытый
    // временный файл, затем публикация жёсткой ссылкой, которая не заменяет
    // уже существующий файл. Иначе соседний процесс (`share-url`, второй
    // `serve`) мог бы прочитать пустой файл, а сбой между созданием и записью
    // оставил бы негодный секрет навсегда.
    let tmp = data_dir.join(format!(
        ".{SECRET_FILE}.{}.tmp",
        crate::export::random_hex(8)?
    ));
    let res = write_private(&tmp, &secret).and_then(|()| publish(&tmp, &path));
    let _ = fs::remove_file(&tmp);
    match res {
        Ok(()) => Ok(secret),
        // Другой процесс опубликовал секрет первым — берём его.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let s = fs::read_to_string(&path)?.trim().to_string();
            validate_secret(&s).map_err(io::Error::other)?;
            Ok(s)
        }
        Err(e) => Err(e),
    }
}

/// Новый файл с секретом, доступный только владельцу, записанный на диск.
fn write_private(path: &Path, secret: &str) -> io::Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(secret.as_bytes())?;
    f.write_all(b"\n")?;
    f.sync_all()
}

/// Публикует готовый файл под именем `path`, не заменяя существующий
/// (`AlreadyExists`, если он уже есть). Где жёстких ссылок нет, файл
/// переименовывается, если имя ещё свободно.
fn publish(tmp: &Path, path: &Path) -> io::Result<()> {
    match fs::hard_link(tmp, path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        Err(_) if path.exists() => Err(io::ErrorKind::AlreadyExists.into()),
        Err(_) => fs::rename(tmp, path),
    }
}

/// Корень ссылки: адрес туннеля без завершающей `/` или, без него, адрес на
/// этом компьютере.
pub fn base_url(public_url: Option<&str>, listen: SocketAddr) -> String {
    match public_url.map(str::trim).filter(|u| !u.is_empty()) {
        Some(u) => u.trim_end_matches('/').to_string(),
        None => format!("http://{listen}"),
    }
}

/// Ссылка для коннектора: `<корень>/c/<секрет>/mcp`.
pub fn connector_url(public_url: Option<&str>, listen: SocketAddr, secret: &str) -> String {
    format!("{}/c/{secret}/mcp", base_url(public_url, listen))
}

/// Имя хоста из внешнего адреса (`https://имя[:порт]/…`), в нижнем регистре:
/// оно разрешается в `Host` и `Origin`.
pub fn public_url_host(public_url: &str) -> Option<String> {
    let u = url::Url::parse(public_url.trim()).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    Some(match u.port() {
        Some(p) => format!("{host}:{p}"),
        None => host,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_is_created_once_and_reused() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let a = load_or_create_secret(&data).unwrap();
        assert_eq!(a.len(), 64);
        assert!(validate_secret(&a).is_ok());
        let b = load_or_create_secret(&data).unwrap();
        assert_eq!(a, b);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(data.join(SECRET_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "права {mode:o}");
        }
    }

    /// Одновременный первый запуск нескольких процессов: все получают один
    /// и тот же целый секрет, временных файлов не остаётся.
    #[test]
    fn concurrent_creation_agrees_on_one_secret() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_path_buf();
        let handles: Vec<_> = (0..16)
            .map(|_| {
                let d = data.clone();
                std::thread::spawn(move || load_or_create_secret(&d).unwrap())
            })
            .collect();
        let got: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(got.iter().all(|s| s == &got[0] && s.len() == 64), "{got:?}");
        let names: Vec<_> = fs::read_dir(&data)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec![SECRET_FILE.to_string()]);
    }

    #[test]
    fn broken_secret_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(SECRET_FILE), "short").unwrap();
        let e = load_or_create_secret(dir.path()).unwrap_err();
        assert!(e.to_string().contains("удалите файл"), "{e}");
    }

    #[test]
    fn urls() {
        let listen: SocketAddr = "127.0.0.1:8787".parse().unwrap();
        let s = "ab".repeat(32);
        assert_eq!(
            connector_url(None, listen, &s),
            format!("http://127.0.0.1:8787/c/{s}/mcp")
        );
        assert_eq!(
            connector_url(Some(" https://t.example.org/ "), listen, &s),
            format!("https://t.example.org/c/{s}/mcp")
        );
        assert_eq!(
            public_url_host("https://T.Example.org/").as_deref(),
            Some("t.example.org")
        );
        assert_eq!(
            public_url_host("https://t.example.org:8443").as_deref(),
            Some("t.example.org:8443")
        );
        assert_eq!(public_url_host("не адрес"), None);
    }
}
