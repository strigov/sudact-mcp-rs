//! Туннель ngrok под управлением службы (`service install --tunnel ngrok`).
//!
//! ChatGPT ходит к серверу из облака, и без туннеля сервер на компьютере ему
//! не виден. Свой автозапуск у ngrok — служба ОС с правами администратора, а
//! на Windows консольная программа при входе открывала бы окно. Поэтому
//! `service run` сам запускает `ngrok http <адрес>` дочерним процессом (на
//! Windows он наследует невидимую консоль сервера), берёт из его журнала
//! публичный адрес, перезапускает ngrok после сбоя и завершает вместе с собой.
//!
//! Адрес — постоянный dev-домен аккаунта ngrok (`*.ngrok-free.app` и
//! подобные): он не меняется между запусками, и ссылку коннектора не нужно
//! менять. Если адрес всё же сменился, процесс выходит с кодом 75, служба
//! перезапускает его, и сервер поднимается с новым адресом.
//!
//! ngrok должен ходить через VPN в режиме TUN (весь трафик): прокси он
//! использует только на платных тарифах, поэтому переменные прокси дочернему
//! процессу не передаются (docs/chatgpt.md).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Код выхода, когда адрес туннеля сменился: служба перезапустит процесс.
pub const EXIT_TUNNEL_URL_CHANGED: i32 = 75;
/// Сколько ждать адрес от ngrok перед запуском сервера.
pub const URL_WAIT: Duration = Duration::from_secs(30);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

const PROXY_VARS: [&str; 8] = [
    "http_proxy",
    "HTTP_PROXY",
    "https_proxy",
    "HTTPS_PROXY",
    "all_proxy",
    "ALL_PROXY",
    "no_proxy",
    "NO_PROXY",
];

/// Публичный адрес из строки журнала ngrok (logfmt):
/// `… msg="started tunnel" … url=https://abc.ngrok-free.app`.
pub fn url_from_log_line(line: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?:^|\s)url="?(https://[A-Za-z0-9.-]+(?::\d+)?)/?"?(?:\s|$)"#)
            .expect("регулярное выражение")
    });
    re.captures(line).map(|c| c[1].to_ascii_lowercase())
}

/// Ищет программу ngrok: явный путь или PATH и обычные места установки.
/// Путь возвращается абсолютным, но символические ссылки не разрешаются:
/// `/snap/bin/ngrok` ведёт на `/usr/bin/snap`, который выбирает программу по
/// имени запуска, а ссылка Homebrew указывает в каталог версии, который
/// исчезает при обновлении.
pub fn find_ngrok(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return p.is_file().then(|| std::path::absolute(p).ok()).flatten();
    }
    let exe = if cfg!(windows) { "ngrok.exe" } else { "ngrok" };
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if cfg!(target_os = "macos") {
        dirs.push("/opt/homebrew/bin".into());
        dirs.push("/usr/local/bin".into());
    } else if cfg!(windows) {
        if let Some(l) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            dirs.push(l.join("Microsoft").join("WinGet").join("Links"));
            dirs.push(l.join("ngrok"));
        }
    } else {
        dirs.push("/usr/local/bin".into());
        dirs.push("/snap/bin".into());
    }
    if let Some(h) = super::home() {
        dirs.push(h.join(".local/bin"));
        dirs.push(h.join("bin"));
    }
    dirs.into_iter()
        .map(|d| d.join(exe))
        .find(|p| p.is_file())
        .and_then(|p| std::path::absolute(&p).ok())
}

fn spawn(ngrok: &Path, listen: &str) -> std::io::Result<Child> {
    let mut c = Command::new(ngrok);
    c.args([
        "http",
        listen,
        "--log",
        "stdout",
        "--log-format",
        "logfmt",
        "--log-level",
        "info",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    for v in PROXY_VARS {
        c.env_remove(v);
    }
    #[cfg(windows)]
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    c.spawn()
}

/// Запущенный туннель: адрес и остановка.
pub struct Tunnel {
    /// Публичный адрес, как только ngrok его сообщит.
    pub url: watch::Receiver<Option<String>>,
    stop: CancellationToken,
    stopped: CancellationToken,
}

impl Tunnel {
    /// Останавливает ngrok и ждёт его завершения (не дольше 5 с). Без этого
    /// при выходе через `process::exit` ngrok пережил бы сервер и занял бы
    /// dev-домен для следующего запуска.
    pub async fn shutdown(&self) {
        self.stop.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.stopped.cancelled()).await;
    }
}

async fn pump<R: tokio::io::AsyncRead + Unpin>(r: R, tx: watch::Sender<Option<String>>) {
    let mut lines = BufReader::new(r).lines();
    while let Ok(Some(l)) = lines.next_line().await {
        handle_line(&l, &tx);
    }
}

/// Запускает ngrok и следит за ним до конца процесса: перезапуск после сбоя
/// с растущей паузой (5 с … 60 с), остановка — [`Tunnel::shutdown`] или
/// завершение среды tokio (`kill_on_drop`).
pub fn start(ngrok: PathBuf, listen: String) -> Tunnel {
    let (tx, rx) = watch::channel(None::<String>);
    let stop = CancellationToken::new();
    let stopped = CancellationToken::new();
    let (stop2, stopped2) = (stop.clone(), stopped.clone());
    tokio::spawn(async move {
        let _done = stopped2.drop_guard();
        let mut backoff = Duration::from_secs(5);
        loop {
            let started = std::time::Instant::now();
            match spawn(&ngrok, &listen) {
                Ok(mut child) => {
                    tracing::info!(path = %ngrok.display(), "туннель ngrok запущен");
                    if let Some(o) = child.stdout.take() {
                        tokio::spawn(pump(o, tx.clone()));
                    }
                    if let Some(e) = child.stderr.take() {
                        tokio::spawn(pump(e, tx.clone()));
                    }
                    tokio::select! {
                        status = child.wait() => match status {
                            Ok(s) => tracing::warn!(status = %s, "ngrok завершился"),
                            Err(e) => tracing::warn!(error = %e, "ngrok: ошибка ожидания"),
                        },
                        _ = stop2.cancelled() => {
                            let _ = child.kill().await;
                            return;
                        }
                    }
                }
                Err(e) => tracing::error!(
                    path = %ngrok.display(),
                    error = %e,
                    "ngrok не запустился"
                ),
            }
            if started.elapsed() > Duration::from_secs(600) {
                backoff = Duration::from_secs(5);
            }
            tracing::info!(seconds = backoff.as_secs(), "перезапуск ngrok после паузы");
            tokio::select! {
                _ = tokio::time::sleep(backoff) => {}
                _ = stop2.cancelled() => return,
            }
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    });
    Tunnel {
        url: rx,
        stop,
        stopped,
    }
}

fn handle_line(line: &str, tx: &watch::Sender<Option<String>>) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    if line.contains("lvl=eror") || line.contains("lvl=crit") || line.contains("ERR_NGROK") {
        tracing::warn!(target: "ngrok", "ngrok: {line}");
    } else {
        tracing::debug!(target: "ngrok", "ngrok: {line}");
    }
    if (line.contains("started tunnel") || line.contains("started endpoint"))
        && let Some(url) = url_from_log_line(line)
    {
        tracing::info!(url = %url, "адрес туннеля ngrok");
        tx.send_replace(Some(url));
    }
}

/// Ждёт адрес от ngrok не дольше `within`.
pub async fn wait_url(
    rx: &mut watch::Receiver<Option<String>>,
    within: Duration,
) -> Option<String> {
    let res = tokio::time::timeout(within, rx.wait_for(|u| u.is_some())).await;
    match res {
        Ok(Ok(v)) => v.clone(),
        _ => None,
    }
}

/// После запуска сервера: если ngrok сообщил другой адрес, ngrok
/// останавливается, а процесс выходит с [`EXIT_TUNNEL_URL_CHANGED`], чтобы
/// служба подняла сервер с новым адресом.
pub fn watch_changes(tunnel: Tunnel, current: Option<String>, data_dir: PathBuf) {
    tokio::spawn(async move {
        let mut rx = tunnel.url.clone();
        while rx.changed().await.is_ok() {
            let new = rx.borrow_and_update().clone();
            if new.is_some() && new != current {
                tracing::warn!(
                    old = current.as_deref().unwrap_or("-"),
                    new = new.as_deref().unwrap_or("-"),
                    "адрес туннеля сменился: перезапуск сервера"
                );
                if let Some(u) = &new {
                    super::remember_public_url(&data_dir, u);
                }
                tunnel.shutdown().await;
                std::process::exit(EXIT_TUNNEL_URL_CHANGED);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_url_from_ngrok_logfmt() {
        let l = r#"t=2026-12-05T10:00:00+0300 lvl=info msg="started tunnel" obj=tunnels name=command_line addr=http://127.0.0.1:8787 url=https://Abc-Def.ngrok-free.app"#;
        assert_eq!(
            url_from_log_line(l).as_deref(),
            Some("https://abc-def.ngrok-free.app")
        );
        let q = r#"lvl=info msg="started endpoint" url="https://x.ngrok-free.dev/" foo=bar"#;
        assert_eq!(
            url_from_log_line(q).as_deref(),
            Some("https://x.ngrok-free.dev")
        );
        assert_eq!(url_from_log_line("addr=http://127.0.0.1:8787"), None);
        assert_eq!(url_from_log_line("myurl=https://evil.example"), None);
    }

    #[test]
    fn handle_line_publishes_only_started_urls() {
        let (tx, rx) = watch::channel(None);
        handle_line(
            r#"lvl=info msg="client session established" url=https://wrong.example"#,
            &tx,
        );
        assert_eq!(*rx.borrow(), None);
        handle_line(
            r#"lvl=info msg="started tunnel" url=https://a.ngrok-free.app"#,
            &tx,
        );
        assert_eq!(rx.borrow().as_deref(), Some("https://a.ngrok-free.app"));
    }

    #[test]
    fn explicit_ngrok_path_must_exist() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(find_ngrok(Some(&dir.path().join("ngrok"))), None);
        let f = dir.path().join("ngrok");
        std::fs::write(&f, "").unwrap();
        assert_eq!(find_ngrok(Some(&f)), Some(f.clone()));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_not_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("snap");
        std::fs::write(&real, "").unwrap();
        let link = dir.path().join("ngrok");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(find_ngrok(Some(&link)), Some(link));
    }
}
