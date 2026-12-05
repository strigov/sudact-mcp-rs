//! Автозапуск локального HTTP-режима при входе в систему (architecture.md, 12.6;
//! docs/chatgpt.md).
//!
//! Для тех, у кого нет Claude Desktop или Claude Code и сервер некому запускать
//! по stdio: прежде всего пользователи ChatGPT. `service install` кладёт
//! бинарник в постоянное место, записывает настройки в `service.json` каталога
//! данных и регистрирует автозапуск средствами ОС без прав администратора:
//!
//! | ОС | Механизм | Где |
//! |---|---|---|
//! | macOS | LaunchAgent | `~/Library/LaunchAgents/io.github.strigov.sudact-mcp-rs.plist` |
//! | Linux | служба systemd пользователя | `~/.config/systemd/user/sudact-mcp-rs.service` |
//! | Windows | задача Планировщика «при входе» | запускает `sudact-mcp-rs-bg.exe` (без окна) |
//!
//! Служба запускает `sudact-mcp-rs --data-dir <каталог> service run`: тот
//! читает `service.json` и поднимает `serve --transport http --local-http`.
//! Настройки в файле, а не в аргументах службы: смена адреса туннеля — это
//! повторный `service install --public-url …`, регистрация не меняется.
//!
//! Коды выхода `service run`: 0 — остановлен штатно, 78 — ошибка настройки
//! (перезапуск бесполезен: systemd и `sudact-mcp-rs-bg.exe` его не делают;
//! в macOS launchd перезапускает при любом ненулевом коде, поэтому там при
//! ошибке настройки код 0 — см. [`exit_code_for_config_error`]), остальное —
//! сбой, служба перезапускает процесс.

pub mod logfile;
pub mod tunnel;

mod launchd;
mod systemd;
mod windows;

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use clap::Parser;
use serde::{Deserialize, Serialize};

use crate::config::{
    Cli, Command, GlobalArgs, ServeArgs, ServiceInstallArgs, ServiceUninstallArgs, TunnelArg,
};

/// Файл настроек службы в каталоге данных.
pub const CONFIG_FILE: &str = "service.json";
/// Каталог журналов в каталоге данных.
pub const LOG_DIR: &str = "logs";
/// Журнал `service run`.
pub const LOG_FILE: &str = "server.log";
/// Код выхода при ошибке настройки (EX_CONFIG из sysexits.h).
pub const EXIT_CONFIG: u8 = 78;
/// Адрес HTTP-режима по умолчанию.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:8787";
/// Сколько ждать ответа сервера после запуска службы.
const START_WAIT: Duration = Duration::from_secs(20);

/// Имя бинарника сервера.
pub const EXE_NAME: &str = if cfg!(windows) {
    "sudact-mcp-rs.exe"
} else {
    "sudact-mcp-rs"
};
/// Запускатель без окна для Планировщика Windows (`src/bin/sudact-mcp-rs-bg.rs`).
pub const BG_EXE_NAME: &str = "sudact-mcp-rs-bg.exe";

/// Код выхода `service run` при ошибке настройки. launchd (`KeepAlive` с
/// `SuccessfulExit = false`) перезапускал бы и код 78 — раз в 30 секунд без
/// конца, поэтому в macOS это 0; исправленные настройки `service install`
/// перезапускает сам.
pub fn exit_code_for_config_error() -> u8 {
    if cfg!(target_os = "macos") {
        0
    } else {
        EXIT_CONFIG
    }
}

/// Ошибка настройки: `service run` завершается кодом [`EXIT_CONFIG`], и служба
/// не перезапускает процесс впустую.
#[derive(Debug)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// Настройки службы (`service.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceConfig {
    /// Адрес туннеля (`https://…`); без него сервер доступен только на этом
    /// компьютере.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    /// Петлевой адрес HTTP-режима.
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    /// Каталог выгрузок по ссылке; по умолчанию `<каталог данных>/exports`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_dir: Option<PathBuf>,
    /// Куда установлен бинарник (для `service uninstall`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_exe: Option<PathBuf>,
    /// Программа ngrok, если туннель ведёт служба (`--tunnel ngrok`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ngrok: Option<PathBuf>,
    /// Общие параметры сервера, заданные при установке (`--upstream-proxy`,
    /// `--rate-per-sec` …), в виде аргументов командной строки: у службы нет
    /// переменных окружения оболочки, из которой её ставили.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub server_args: Vec<String>,
}

fn default_listen() -> SocketAddr {
    DEFAULT_LISTEN.parse().expect("адрес по умолчанию")
}

impl Default for ServiceConfig {
    fn default() -> Self {
        ServiceConfig {
            public_url: None,
            listen: default_listen(),
            export_dir: None,
            installed_exe: None,
            ngrok: None,
            server_args: Vec::new(),
        }
    }
}

/// Значения общих параметров сервера по умолчанию (`config::GlobalArgs`).
const DEFAULT_RATE_PER_SEC: f64 = 1.0;
const DEFAULT_DAILY_CAP: u32 = 3000;
const DEFAULT_JOB_MAX_REQUESTS: u32 = 300;

/// Задан ли параметр явно в этом процессе: в командной строке или
/// переменной окружения.
pub fn given_in_process(flag: &str, env: &str) -> bool {
    let eq = format!("{flag}=");
    std::env::args_os()
        .skip(1)
        .any(|a| a.to_str().is_some_and(|a| a == flag || a.starts_with(&eq)))
        || std::env::var_os(env).is_some_and(|v| !v.is_empty())
}

/// Общие параметры сервера в виде аргументов: отличные от умолчаний и
/// заданные явно (`given(флаг, переменная)`), даже если равны умолчанию, —
/// так явное `--rate-per-sec 1` заменяет сохранённое значение. Учитываются
/// и переменные `SUDACT_*`: служба их не увидит.
pub fn server_args_from(
    g: &GlobalArgs,
    given: impl Fn(&str, &str) -> bool,
) -> Result<Vec<String>, ConfigError> {
    let mut v = Vec::new();
    let mut opt = |name: &str, val: String| {
        v.push(name.to_string());
        v.push(val);
    };
    if let Some(p) = g.upstream_proxy.as_deref().filter(|p| !p.trim().is_empty()) {
        opt("--upstream-proxy", p.to_string());
    }
    if let Some(u) = g.user_agent.as_deref().filter(|u| !u.trim().is_empty()) {
        opt("--user-agent", u.to_string());
    }
    if g.rate_per_sec != DEFAULT_RATE_PER_SEC || given("--rate-per-sec", "SUDACT_RATE_PER_SEC") {
        opt("--rate-per-sec", g.rate_per_sec.to_string());
    }
    if g.daily_cap != DEFAULT_DAILY_CAP || given("--daily-cap", "SUDACT_DAILY_CAP") {
        opt("--daily-cap", g.daily_cap.to_string());
    }
    if g.job_max_requests != DEFAULT_JOB_MAX_REQUESTS
        || given("--job-max-requests", "SUDACT_JOB_MAX_REQUESTS")
    {
        opt("--job-max-requests", g.job_max_requests.to_string());
    }
    if let Some(d) = &g.dicts_file {
        let abs = crate::export::files::absolute(d)
            .map_err(|e| ConfigError(format!("--dicts-file {}: {e}", d.display())))?;
        let s = abs
            .to_str()
            .ok_or_else(|| ConfigError(format!("--dicts-file {}: путь не в UTF-8", d.display())))?;
        opt("--dicts-file", s.to_string());
    }
    if g.no_doc_cache {
        v.push("--no-doc-cache".into());
    }
    if g.sync_fallback {
        v.push("--sync-fallback".into());
    }
    Ok(v)
}

impl ServiceConfig {
    /// Настройки из каталога данных; `None`, если файла нет.
    pub fn load(data_dir: &Path) -> Result<Option<Self>, ConfigError> {
        let path = data_dir.join(CONFIG_FILE);
        match fs::read_to_string(&path) {
            Ok(s) => serde_json::from_str(&s).map(Some).map_err(|e| {
                ConfigError(format!(
                    "{}: {e}; исправьте файл или выполните `sudact-mcp-rs service install` заново",
                    path.display()
                ))
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(ConfigError(format!("{}: {e}", path.display()))),
        }
    }

    /// Записывает настройки целиком: временный файл, затем переименование.
    pub fn save(&self, data_dir: &Path) -> io::Result<()> {
        fs::create_dir_all(data_dir)?;
        let path = data_dir.join(CONFIG_FILE);
        let tmp = data_dir.join(format!(
            ".{CONFIG_FILE}.{}.tmp",
            crate::export::random_hex(8)?
        ));
        let mut text = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        text.push('\n');
        // Только владельцу: в server_args может быть прокси с паролем.
        let write = || -> io::Result<()> {
            let mut o = fs::OpenOptions::new();
            o.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
            io::Write::write_all(&mut o.open(&tmp)?, text.as_bytes())
        };
        let res = write().and_then(|()| fs::rename(&tmp, &path));
        if res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        res
    }

    /// Прежние настройки, поверх — то, что задано в `service install`.
    /// Пустой `--public-url ""` убирает адрес туннеля.
    pub fn merged(
        prev: Option<Self>,
        a: &ServiceInstallArgs,
        server_args: Vec<String>,
    ) -> Result<Self, ConfigError> {
        let mut c = prev.unwrap_or_default();
        // Параметры сервера заменяются набором целиком: так сохранённое
        // не смешивается с новым, а повторная установка без них ничего не теряет.
        if a.reset_server_options || !server_args.is_empty() {
            c.server_args = server_args;
        }
        // `--ngrok-path` без `--tunnel` означает ngrok.
        let tunnel = match (a.tunnel, &a.ngrok_path) {
            (None, Some(_)) => Some(TunnelArg::Ngrok),
            (t, _) => t,
        };
        if let Some(u) = &a.public_url {
            let u = normalize_public_url(u).map_err(ConfigError)?;
            // Адрес, заданный при ngrok, служба сразу заменила бы адресом ngrok.
            let ngrok_stays = match tunnel {
                Some(TunnelArg::Ngrok) => true,
                Some(TunnelArg::None) => false,
                None => c.ngrok.is_some(),
            };
            if u.is_some() && ngrok_stays {
                return Err(ConfigError(
                    "--public-url: адрес туннеля берётся из ngrok, которого ведёт служба; чтобы указать свой туннель, добавьте --tunnel none".into(),
                ));
            }
            c.public_url = u;
        }
        if let Some(l) = a.listen {
            c.listen = l;
        }
        match tunnel {
            Some(TunnelArg::Ngrok) => {
                c.ngrok = Some(tunnel::find_ngrok(a.ngrok_path.as_deref()).ok_or_else(|| {
                    ConfigError(match &a.ngrok_path {
                        Some(p) => format!("--ngrok-path {}: файла нет", p.display()),
                        None => "ngrok не найден: установите его (docs/chatgpt.md) или укажите путь в --ngrok-path".into(),
                    })
                })?);
            }
            Some(TunnelArg::None) => c.ngrok = None,
            None => {}
        }
        if let Some(d) = &a.export_dir {
            c.export_dir = Some(
                crate::export::files::absolute(d)
                    .map_err(|e| ConfigError(format!("--export-dir {}: {e}", d.display())))?,
            );
        }
        c.validate()?;
        Cli::try_parse_from(c.serve_argv())
            .map_err(|e| ConfigError(format!("параметры сервера: {e}")))?;
        Ok(c)
    }

    /// Проверка перед запуском: петлевой адрес, понятный адрес туннеля.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !self.listen.ip().is_loopback() {
            return Err(ConfigError(format!(
                "listen: служба слушает только петлевой адрес (127.0.0.1 или ::1), а задан {}; наружу сервер выводит туннель",
                self.listen
            )));
        }
        if let Some(u) = &self.public_url
            && normalize_public_url(u).map_err(ConfigError)?.as_deref() != Some(u.as_str())
        {
            return Err(ConfigError(format!(
                "public_url «{u}»: ожидается адрес вида https://имя.example"
            )));
        }
        Ok(())
    }

    /// Аргументы `serve` для этих настроек.
    fn serve_argv(&self) -> Vec<OsString> {
        let mut v: Vec<OsString> = [
            "sudact-mcp-rs",
            "serve",
            "--transport",
            "http",
            "--local-http",
            "--listen",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        // Общие параметры — перед подкомандой, как их понимает clap.
        let at = 1;
        for (i, s) in self.server_args.iter().enumerate() {
            v.insert(at + i, s.into());
        }
        v.push(self.listen.to_string().into());
        if let Some(u) = &self.public_url {
            v.push("--public-url".into());
            v.push(u.into());
        }
        if let Some(d) = &self.export_dir {
            v.push("--export-dir".into());
            v.push(d.into());
        }
        v
    }
}

/// Адрес туннеля без завершающей `/`; пустая строка — `None`. Путь, запрос
/// и фрагмент не допускаются: к адресу дописывается `/c/<секрет>/mcp`.
pub fn normalize_public_url(u: &str) -> Result<Option<String>, String> {
    let t = u.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let bad = || {
        format!("--public-url: ожидается адрес туннеля вида https://имя.example, получено «{t}»")
    };
    let p = url::Url::parse(t).map_err(|_| bad())?;
    if !matches!(p.scheme(), "https" | "http")
        || p.host_str().is_none()
        || !p.username().is_empty()
        || p.password().is_some()
        || p.query().is_some()
        || p.fragment().is_some()
        || p.path() != "/"
    {
        return Err(bad());
    }
    Ok(Some(t.trim_end_matches('/').to_string()))
}

/// Каталоги установки.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// Каталог данных: база, секрет, `service.json`, журналы.
    pub data_dir: PathBuf,
    /// Куда кладётся бинарник.
    pub bin_dir: PathBuf,
}

impl Layout {
    /// Каталог данных — `--data-dir` или каталог по правилам ОС; бинарники —
    /// `bin_dir` или каталог по правилам ОС.
    pub fn resolve(data_dir: Option<&Path>, bin_dir: Option<&Path>) -> anyhow::Result<Self> {
        let data_dir = match data_dir {
            Some(d) => crate::export::files::absolute(d)
                .with_context(|| format!("каталог данных {}", d.display()))?,
            None => default_data_dir().context(
                "не удалось определить каталог данных (нет HOME или LOCALAPPDATA); задайте --data-dir",
            )?,
        };
        let bin_dir = match bin_dir {
            Some(d) => crate::export::files::absolute(d)
                .with_context(|| format!("каталог бинарника {}", d.display()))?,
            None => default_bin_dir().context(
                "не удалось определить каталог для бинарника (нет HOME или LOCALAPPDATA); задайте --bin-dir",
            )?,
        };
        Ok(Layout { data_dir, bin_dir })
    }

    pub fn exe(&self) -> PathBuf {
        self.bin_dir.join(EXE_NAME)
    }

    pub fn bg_exe(&self) -> PathBuf {
        self.bin_dir.join(BG_EXE_NAME)
    }

    pub fn log_dir(&self) -> PathBuf {
        self.data_dir.join(LOG_DIR)
    }

    pub fn log_file(&self) -> PathBuf {
        self.log_dir().join(LOG_FILE)
    }
}

/// Журнал `service run` для каталога данных из командной строки; `None`,
/// если каталог не определить (тогда журнал идёт в stderr).
pub fn run_log_file(data_dir: Option<&Path>) -> Option<PathBuf> {
    let d = match data_dir {
        Some(d) => crate::export::files::absolute(d).ok()?,
        None => default_data_dir()?,
    };
    Some(d.join(LOG_DIR).join(LOG_FILE))
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

fn home() -> Option<PathBuf> {
    if cfg!(windows) {
        env_path("USERPROFILE")
    } else {
        env_path("HOME")
    }
}

/// Каталог данных по правилам ОС — тот же, что у `scripts/launch` и пакета
/// `.mcpb`: секрет и ссылка коннектора у них общие.
pub fn default_data_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        Some(env_path("LOCALAPPDATA")?.join("sudact-mcp-rs").join("data"))
    } else if cfg!(target_os = "macos") {
        Some(home()?.join("Library/Application Support/sudact-mcp-rs"))
    } else {
        let base = env_path("XDG_DATA_HOME").or_else(|| Some(home()?.join(".local/share")))?;
        Some(base.join("sudact-mcp-rs"))
    }
}

/// Каталог бинарника по правилам ОС: `~/.local/bin` или
/// `%LOCALAPPDATA%\Programs\sudact-mcp-rs`.
pub fn default_bin_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        Some(
            env_path("LOCALAPPDATA")?
                .join("Programs")
                .join("sudact-mcp-rs"),
        )
    } else {
        Some(home()?.join(".local/bin"))
    }
}

/// Что регистрируется в автозапуске.
#[derive(Debug, Clone)]
pub struct Registration {
    /// Программа: бинарник сервера или, в Windows, запускатель без окна.
    pub program: PathBuf,
    /// Её аргументы: `--data-dir <каталог> service run`.
    pub args: Vec<String>,
    pub data_dir: PathBuf,
    pub log_dir: PathBuf,
}

impl Registration {
    fn new(layout: &Layout) -> anyhow::Result<Self> {
        let program = if cfg!(windows) {
            layout.bg_exe()
        } else {
            layout.exe()
        };
        Ok(Registration {
            program,
            args: vec![
                "--data-dir".into(),
                path_str(&layout.data_dir)?.to_string(),
                "service".into(),
                "run".into(),
            ],
            data_dir: layout.data_dir.clone(),
            log_dir: layout.log_dir(),
        })
    }
}

/// Путь строкой: файлы служб пишутся в UTF-8.
pub(crate) fn path_str(p: &Path) -> anyhow::Result<&str> {
    p.to_str()
        .with_context(|| format!("путь {} не в UTF-8", p.display()))
}

/// Итог запуска службы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Started {
    /// Служба запущена сейчас.
    Now,
    /// Не запускалась по просьбе (`--no-start`).
    Skipped,
    /// Запустится при следующем входе; причина — для пользователя.
    Deferred(String),
}

/// Состояние регистрации для `service status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Registered {
    No,
    Yes(String),
}

mod platform {
    #[cfg(target_os = "macos")]
    pub use super::launchd::{install, preflight, query, stop, uninstall};
    #[cfg(all(unix, not(target_os = "macos")))]
    pub use super::systemd::{install, preflight, query, stop, uninstall};
    #[cfg(windows)]
    pub use super::windows::{install, preflight, query, stop, uninstall};
}

/// Служба не должна работать от root: каталог данных и автозапуск — пользователя.
fn refuse_root() -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        // SAFETY: geteuid без аргументов и без побочных эффектов.
        if unsafe { libc::geteuid() } == 0 {
            bail!(
                "запустите без sudo, от своего пользователя: автозапуск ставится для того, кто входит в систему"
            );
        }
    }
    Ok(())
}

/// Копирует бинарник в постоянное место: временный файл рядом и переименование
/// (macOS убивает процесс, если подписанный файл менять на месте). В Windows
/// занятый файл сначала отодвигается в сторону: заменить его нельзя.
fn install_file(src: &Path, dst: &Path) -> anyhow::Result<()> {
    if same_file(src, dst) {
        return Ok(());
    }
    let dir = dst.parent().context("у пути бинарника нет каталога")?;
    fs::create_dir_all(dir).with_context(|| format!("не создан каталог {}", dir.display()))?;
    let name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .context("имя бинарника")?;
    let tmp = dir.join(format!(".{name}.{}.tmp", crate::export::random_hex(8)?));
    let res = (|| -> anyhow::Result<()> {
        fs::copy(src, &tmp)
            .with_context(|| format!("не скопирован {} в {}", src.display(), dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        }
        #[cfg(windows)]
        if dst.exists() {
            let old = dir.join(format!(".{name}.{}.old", crate::export::random_hex(8)?));
            fs::rename(dst, &old).with_context(|| {
                format!(
                    "{} занят: закройте программы, которые его запустили",
                    dst.display()
                )
            })?;
            let _ = fs::remove_file(&old);
        }
        fs::rename(&tmp, dst).with_context(|| format!("не записан {}", dst.display()))?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

/// Удаляет остатки прежних замен (`.*.old`, `.*.tmp`) в каталоге бинарника.
fn cleanup_bin_dir(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let n = e.file_name();
        let n = n.to_string_lossy();
        if n.starts_with(".sudact-mcp-rs") && (n.ends_with(".old") || n.ends_with(".tmp")) {
            let _ = fs::remove_file(e.path());
        }
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Сервер отвечает на `/healthz` по петлевому адресу (мимо прокси и VPN).
pub async fn healthy(listen: SocketAddr) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
    else {
        return false;
    };
    client
        .get(format!("http://{listen}/healthz"))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
}

async fn wait_healthy(listen: SocketAddr, within: Duration) -> bool {
    let t0 = Instant::now();
    loop {
        if healthy(listen).await {
            return true;
        }
        if t0.elapsed() >= within {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn connector_url(c: &ServiceConfig, data_dir: &Path) -> anyhow::Result<String> {
    let secret = crate::http::local::load_or_create_secret(data_dir)
        .with_context(|| format!("секрет локального HTTP-режима в {}", data_dir.display()))?;
    Ok(crate::http::local::connector_url(
        c.public_url.as_deref(),
        c.listen,
        &secret,
    ))
}

/// `service install`.
pub async fn install(g: &GlobalArgs, a: ServiceInstallArgs) -> anyhow::Result<()> {
    refuse_root()?;
    // Без менеджера служб (WSL, контейнер) программа и настройки всё равно
    // ставятся: сервер запускается вручную `service run`.
    let preflight = platform::preflight();
    let layout = Layout::resolve(g.data_dir.as_deref(), a.bin_dir.as_deref())?;
    fs::create_dir_all(layout.log_dir())
        .with_context(|| format!("не создан каталог {}", layout.log_dir().display()))?;
    let prev = ServiceConfig::load(&layout.data_dir).ok().flatten();
    let mut cfg = ServiceConfig::merged(prev, &a, server_args_from(g, given_in_process)?)?;
    let src = std::env::current_exe().context("не найден путь к запущенному бинарнику")?;
    let bg_src = src.with_file_name(BG_EXE_NAME);
    // Все проверки — до остановки работающего сервера и замены файлов.
    if cfg!(windows) && !bg_src.is_file() {
        bail!(
            "рядом с {} нет {BG_EXE_NAME}: распакуйте архив выпуска целиком",
            src.display()
        );
    }
    // Секрет создаётся до запуска службы: ссылка готова сразу.
    connector_url(&cfg, &layout.data_dir)?;

    // Остановить прежний экземпляр до замены файлов: в Windows занятый
    // бинарник не заменить.
    if preflight.is_ok() {
        platform::stop()?;
    }

    install_file(&src, &layout.exe())?;
    if cfg!(windows) {
        install_file(&bg_src, &layout.bg_exe())?;
    }
    cleanup_bin_dir(&layout.bin_dir);
    cfg.installed_exe = Some(layout.exe());
    cfg.save(&layout.data_dir)
        .with_context(|| format!("не записаны настройки в {}", layout.data_dir.display()))?;

    if let Err(e) = preflight {
        println!("Бинарник: {}", layout.exe().display());
        println!("Каталог данных: {}", layout.data_dir.display());
        println!();
        println!("Автозапуск не установлен: {e:#}");
        println!("Запускайте сервер сами; он работает, пока открыт терминал:");
        println!("  {}", run_command(&layout, g.data_dir.is_some()));
        let url = connector_url(&cfg, &layout.data_dir)?;
        print_url(&cfg, &url, &layout.exe());
        return Ok(());
    }

    let reg = Registration::new(&layout)?;
    let started = platform::install(&reg, !a.no_start)?;

    println!("Бинарник: {}", layout.exe().display());
    println!("Каталог данных: {}", layout.data_dir.display());
    println!("Журнал: {}", layout.log_file().display());
    match &started {
        Started::Now => {
            // С ngrok сервер стартует после того, как туннель сообщит адрес.
            let within = if cfg.ngrok.is_some() {
                START_WAIT + tunnel::URL_WAIT
            } else {
                START_WAIT
            };
            if wait_healthy(cfg.listen, within).await {
                println!("Сервер запущен и будет запускаться при входе в систему.");
            } else {
                println!(
                    "Автозапуск установлен, но сервер за {} с не ответил на http://{}/healthz.",
                    within.as_secs(),
                    cfg.listen
                );
                print_log_tail(&layout);
                bail!("сервер не запустился; подробности — `sudact-mcp-rs service status`");
            }
        }
        Started::Skipped => {
            println!("Автозапуск установлен; сервер запустится при следующем входе.")
        }
        Started::Deferred(why) => println!("Автозапуск установлен. {why}"),
    }
    if let Some(ngrok) = &cfg.ngrok {
        // Адрес ngrok служба записывает в service.json сама.
        if let Ok(Some(c)) = ServiceConfig::load(&layout.data_dir) {
            cfg.public_url = c.public_url;
        }
        println!("Туннель: ngrok ({}), его ведёт служба.", ngrok.display());
    }
    let url = connector_url(&cfg, &layout.data_dir)?;
    print_url(&cfg, &url, &layout.exe());
    if !cfg!(windows) && !on_path(&layout.bin_dir) {
        println!(
            "Каталог {} не в PATH: команды вызывайте полным путём или добавьте его в PATH.",
            layout.bin_dir.display()
        );
    }
    Ok(())
}

/// Команда ручного запуска сервера с настройками службы.
fn run_command(layout: &Layout, custom_data_dir: bool) -> String {
    let exe = format!("\"{}\"", layout.exe().display());
    if custom_data_dir {
        format!(
            "{exe} --data-dir \"{}\" service run",
            layout.data_dir.display()
        )
    } else {
        format!("{exe} service run")
    }
}

fn print_url(cfg: &ServiceConfig, url: &str, exe: &Path) {
    println!();
    match &cfg.public_url {
        Some(_) => {
            println!("Ссылка для коннектора (аутентификация — «No authentication»):");
            println!("{url}");
        }
        None if cfg.ngrok.is_some() => {
            println!("Адрес на этом компьютере: {url}");
            println!(
                "ngrok ещё не сообщил адрес туннеля. Проверьте: токен добавлен (`ngrok config add-authtoken <токен>`), VPN в режиме «весь трафик». Ссылку покажет `service status`; подробности — в журнале."
            );
        }
        None => {
            println!("Адрес на этом компьютере: {url}");
            println!(
                "Для ChatGPT нужен туннель (docs/chatgpt.md). Когда у туннеля будет адрес, выполните:"
            );
            println!(
                "  \"{}\" service install --public-url https://<адрес туннеля>",
                exe.display()
            );
        }
    }
}

fn print_log_tail(layout: &Layout) {
    let lines = logfile::tail(&layout.log_file(), 15);
    if !lines.is_empty() {
        println!("Последние строки журнала {}:", layout.log_file().display());
        for l in lines {
            println!("  {l}");
        }
    }
}

fn on_path(dir: &Path) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|x| same_file(&x, dir) || x == dir))
}

/// `service uninstall`.
pub fn uninstall(g: &GlobalArgs, a: ServiceUninstallArgs) -> anyhow::Result<()> {
    refuse_root()?;
    let layout = Layout::resolve(g.data_dir.as_deref(), a.bin_dir.as_deref())?;
    let cfg = ServiceConfig::load(&layout.data_dir).ok().flatten();
    let was = platform::uninstall()?;
    println!(
        "{}",
        if was {
            "Автозапуск снят, сервер остановлен."
        } else {
            "Автозапуск не был установлен."
        }
    );

    let exe = cfg
        .as_ref()
        .and_then(|c| c.installed_exe.clone())
        .unwrap_or_else(|| layout.exe());
    let mut files = vec![exe.clone()];
    if cfg!(windows)
        && let Some(dir) = exe.parent()
    {
        files.push(dir.join(BG_EXE_NAME));
    }
    #[cfg(windows)]
    let me = std::env::current_exe().ok();
    for f in files {
        if !f.exists() {
            continue;
        }
        #[cfg(windows)]
        if me.as_deref().is_some_and(|m| same_file(m, &f)) {
            match windows::remove_running_exe(&f) {
                Ok(()) => println!("Удалён {}", f.display()),
                Err(e) => println!("Не удалён {} (удалите вручную): {e:#}", f.display()),
            }
            continue;
        }
        match fs::remove_file(&f) {
            Ok(()) => println!("Удалён {}", f.display()),
            Err(e) => println!("Не удалён {}: {e}", f.display()),
        }
    }
    #[cfg(windows)]
    if let Some(dir) = exe.parent() {
        cleanup_bin_dir(dir);
        // Каталог программы — только наш: пустой (или с одним
        // переименованным `.old`, который удалится после выхода) удаляется
        // вместе с записью в PATH, которую добавил install.ps1.
        let only_old = fs::read_dir(dir).is_ok_and(|rd| {
            rd.flatten().all(|e| {
                let n = e.file_name();
                let n = n.to_string_lossy();
                n.starts_with(".sudact-mcp-rs") && n.ends_with(".old")
            })
        });
        if fs::remove_dir(dir).is_ok() || !dir.exists() || only_old {
            match windows::remove_from_user_path(dir) {
                Ok(true) => println!("{} убран из PATH", dir.display()),
                Ok(false) => {}
                Err(e) => println!("{} не убран из PATH: {e:#}", dir.display()),
            }
        }
    }
    if a.purge {
        match fs::remove_dir_all(&layout.data_dir) {
            Ok(()) => println!("Удалён каталог данных {}", layout.data_dir.display()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => println!(
                "Не удалён каталог данных {}: {e}",
                layout.data_dir.display()
            ),
        }
    } else {
        println!(
            "Каталог данных оставлен: {} (секрет ссылки коннектора; удалить — `service uninstall --purge`).",
            layout.data_dir.display()
        );
    }
    Ok(())
}

/// `service status`: ошибка, если сервер не отвечает.
pub async fn status(g: &GlobalArgs) -> anyhow::Result<()> {
    let layout = Layout::resolve(g.data_dir.as_deref(), None)?;
    let cfg = ServiceConfig::load(&layout.data_dir)?;
    match platform::query()? {
        Registered::Yes(d) => println!("Автозапуск: установлен ({d})"),
        Registered::No => println!("Автозапуск: не установлен"),
    }
    let cfg = cfg.unwrap_or_default();
    let up = healthy(cfg.listen).await;
    println!(
        "Сервер: {} (http://{})",
        if up {
            "отвечает"
        } else {
            "не отвечает"
        },
        cfg.listen
    );
    println!("Каталог данных: {}", layout.data_dir.display());
    println!(
        "Адрес туннеля: {}",
        cfg.public_url.as_deref().unwrap_or("не задан")
    );
    if let Some(n) = &cfg.ngrok {
        println!("Туннель ведёт служба: ngrok ({})", n.display());
    }
    if layout
        .data_dir
        .join(crate::http::local::SECRET_FILE)
        .exists()
    {
        println!(
            "Ссылка для коннектора: {}",
            connector_url(&cfg, &layout.data_dir)?
        );
    }
    println!("Журнал: {}", layout.log_file().display());
    if !up {
        print_log_tail(&layout);
        bail!("сервер не отвечает");
    }
    Ok(())
}

/// Запоминает адрес туннеля, полученный от ngrok, в `service.json` (его
/// показывают `service status` и `service install`).
pub(crate) fn remember_public_url(data_dir: &Path, url: &str) {
    let res = ServiceConfig::load(data_dir)
        .map_err(|e| e.0)
        .and_then(|c| {
            let mut c = c.unwrap_or_default();
            if c.public_url.as_deref() == Some(url) {
                return Ok(());
            }
            c.public_url = Some(url.to_string());
            c.save(data_dir).map_err(|e| e.to_string())
        });
    if let Err(e) = res {
        tracing::warn!(error = %e, "адрес туннеля не записан в service.json");
    }
}

/// `service run`: настройки службы → аргументы `serve`. Если туннель ведёт
/// служба, сначала запускается ngrok и сервер поднимается с его адресом.
pub async fn run_args(g: &GlobalArgs) -> anyhow::Result<(GlobalArgs, ServeArgs)> {
    let layout =
        Layout::resolve(g.data_dir.as_deref(), None).map_err(|e| ConfigError(format!("{e:#}")))?;
    let mut cfg = ServiceConfig::load(&layout.data_dir)?.ok_or_else(|| {
        ConfigError(format!(
            "нет {}: сначала выполните `sudact-mcp-rs service install`",
            layout.data_dir.join(CONFIG_FILE).display()
        ))
    })?;
    cfg.validate()?;
    if cfg!(target_os = "macos") {
        launchd::trim_err_log(&layout.log_dir());
    }
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        listen = %cfg.listen,
        public_url = cfg.public_url.as_deref().unwrap_or("-"),
        ngrok = cfg.ngrok.as_deref().map(|p| p.display().to_string()).unwrap_or_else(|| "-".into()),
        "служба автозапуска"
    );
    if let Some(ngrok) = cfg.ngrok.clone() {
        let mut t = tunnel::start(ngrok, cfg.listen.to_string());
        match tunnel::wait_url(&mut t.url, tunnel::URL_WAIT).await {
            Some(u) => {
                if cfg.public_url.as_deref() != Some(u.as_str()) {
                    remember_public_url(&layout.data_dir, &u);
                    cfg.public_url = Some(u);
                }
            }
            None => tracing::warn!(
                "ngrok не сообщил адрес за {} с (нет токена? VPN не в режиме TUN?); сервер запускается с прежним адресом",
                tunnel::URL_WAIT.as_secs()
            ),
        }
        tunnel::watch_changes(t, cfg.public_url.clone(), layout.data_dir.clone());
    }
    let cli = Cli::try_parse_from(cfg.serve_argv())
        .map_err(|e| ConfigError(format!("настройки службы: {e}")))?;
    let Command::Serve(a) = cli.command else {
        unreachable!("serve_argv начинается с serve")
    };
    // Общие параметры — из service.json; каталог данных и формат журнала —
    // как у самого `service run`.
    let mut sg = cli.global;
    sg.data_dir = Some(layout.data_dir);
    sg.log_format = g.log_format;
    Ok((sg, a))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(public_url: Option<&str>) -> ServiceInstallArgs {
        ServiceInstallArgs {
            public_url: public_url.map(str::to_string),
            listen: None,
            export_dir: None,
            bin_dir: None,
            no_start: false,
            tunnel: None,
            ngrok_path: None,
            reset_server_options: false,
        }
    }

    fn global(argv: &[&str]) -> GlobalArgs {
        let mut v = vec!["x"];
        v.extend_from_slice(argv);
        v.push("doctor");
        Cli::try_parse_from(v).unwrap().global
    }

    #[test]
    fn public_url_normalization() {
        assert_eq!(normalize_public_url(" "), Ok(None));
        assert_eq!(
            normalize_public_url(" https://abc.ngrok-free.app/ "),
            Ok(Some("https://abc.ngrok-free.app".into()))
        );
        assert_eq!(
            normalize_public_url("https://host.ts.net:8443"),
            Ok(Some("https://host.ts.net:8443".into()))
        );
        for bad in [
            "abc.ngrok-free.app",
            "ftp://x.example",
            "https://x.example/c/123/mcp",
            "https://x.example/?a=1",
            "https://user:pw@x.example",
        ] {
            assert!(normalize_public_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn config_merge_keeps_previous_values() {
        let c = ServiceConfig::merged(None, &args(Some("https://t.example/")), vec![]).unwrap();
        assert_eq!(c.public_url.as_deref(), Some("https://t.example"));
        assert_eq!(c.listen, default_listen());

        let mut a = args(None);
        a.listen = Some("127.0.0.1:9000".parse().unwrap());
        let c2 = ServiceConfig::merged(Some(c.clone()), &a, vec![]).unwrap();
        assert_eq!(c2.public_url.as_deref(), Some("https://t.example"));
        assert_eq!(c2.listen.port(), 9000);

        let c3 = ServiceConfig::merged(Some(c2), &args(Some("")), vec![]).unwrap();
        assert_eq!(c3.public_url, None);

        let mut a = args(None);
        a.listen = Some("0.0.0.0:8787".parse().unwrap());
        assert!(ServiceConfig::merged(None, &a, vec![]).is_err());
    }

    #[test]
    fn server_options_are_kept_until_replaced() {
        assert!(
            server_args_from(&global(&[]), |_, _| false)
                .unwrap()
                .is_empty()
        );
        let sa = server_args_from(
            &global(&[
                "--upstream-proxy",
                "socks5://127.0.0.1:1080",
                "--rate-per-sec",
                "0.5",
                "--sync-fallback",
            ]),
            |_, _| false,
        )
        .unwrap();
        assert_eq!(
            sa,
            [
                "--upstream-proxy",
                "socks5://127.0.0.1:1080",
                "--rate-per-sec",
                "0.5",
                "--sync-fallback"
            ]
        );
        let c = ServiceConfig::merged(None, &args(None), sa.clone()).unwrap();
        assert_eq!(c.server_args, sa);
        // Повторная установка без параметров их не теряет.
        let c2 = ServiceConfig::merged(Some(c.clone()), &args(None), vec![]).unwrap();
        assert_eq!(c2.server_args, sa);
        // Новый набор заменяет прежний целиком.
        let c3 = ServiceConfig::merged(
            Some(c2),
            &args(None),
            vec!["--daily-cap".into(), "100".into()],
        )
        .unwrap();
        assert_eq!(c3.server_args, ["--daily-cap", "100"]);
        let mut a = args(None);
        a.reset_server_options = true;
        let c4 = ServiceConfig::merged(Some(c3), &a, vec![]).unwrap();
        assert!(c4.server_args.is_empty());
        // Явно заданное значение по умолчанию тоже попадает в набор.
        let d = server_args_from(&global(&["--rate-per-sec", "1"]), |f, _| {
            f == "--rate-per-sec"
        })
        .unwrap();
        assert_eq!(d, ["--rate-per-sec", "1"]);
        // Порядок: общие параметры перед подкомандой.
        let argv = c.serve_argv();
        assert_eq!(argv[1], "--upstream-proxy");
        assert!(argv.iter().position(|s| s == "serve").unwrap() > 5);
    }

    #[test]
    fn public_url_conflicts_with_ngrok() {
        let dir = tempfile::tempdir().unwrap();
        let ng = dir.path().join("ngrok");
        fs::write(&ng, "").unwrap();
        // --ngrok-path без --tunnel включает ngrok.
        let mut a = args(None);
        a.ngrok_path = Some(ng.clone());
        let c = ServiceConfig::merged(None, &a, vec![]).unwrap();
        assert_eq!(c.ngrok.as_deref(), Some(ng.as_path()));
        // Свой адрес при ngrok молча затёрся бы — ошибка.
        assert!(
            ServiceConfig::merged(Some(c.clone()), &args(Some("https://my.example")), vec![])
                .is_err()
        );
        let mut a = args(Some("https://my.example"));
        a.tunnel = Some(TunnelArg::None);
        let c2 = ServiceConfig::merged(Some(c.clone()), &a, vec![]).unwrap();
        assert_eq!(c2.ngrok, None);
        assert_eq!(c2.public_url.as_deref(), Some("https://my.example"));
        // Пустой адрес при ngrok допустим.
        assert!(ServiceConfig::merged(Some(c), &args(Some("")), vec![]).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn config_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        ServiceConfig::default().save(dir.path()).unwrap();
        let m = fs::metadata(dir.path().join(CONFIG_FILE)).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn config_roundtrip_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(ServiceConfig::load(dir.path()).unwrap(), None);
        let c = ServiceConfig {
            public_url: Some("https://t.example".into()),
            ..Default::default()
        };
        c.save(dir.path()).unwrap();
        assert_eq!(ServiceConfig::load(dir.path()).unwrap(), Some(c));
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec![CONFIG_FILE.to_string()]);

        fs::write(dir.path().join(CONFIG_FILE), "{").unwrap();
        assert!(ServiceConfig::load(dir.path()).is_err());
        // Старый файл без новых полей читается.
        fs::write(dir.path().join(CONFIG_FILE), "{}").unwrap();
        assert_eq!(
            ServiceConfig::load(dir.path()).unwrap(),
            Some(ServiceConfig::default())
        );
    }

    #[tokio::test]
    async fn run_args_build_serve() {
        let dir = tempfile::tempdir().unwrap();
        let g = Cli::try_parse_from(["x", "--data-dir", dir.path().to_str().unwrap(), "doctor"])
            .unwrap()
            .global;
        let e = run_args(&g).await.unwrap_err();
        assert!(e.downcast_ref::<ConfigError>().is_some(), "{e:#}");

        ServiceConfig {
            public_url: Some("https://t.example".into()),
            listen: "127.0.0.1:9001".parse().unwrap(),
            export_dir: Some(dir.path().join("exp")),
            installed_exe: None,
            ngrok: None,
            server_args: vec![
                "--rate-per-sec".into(),
                "0.5".into(),
                "--no-doc-cache".into(),
            ],
        }
        .save(dir.path())
        .unwrap();
        let (g2, a) = run_args(&g).await.unwrap();
        assert_eq!(g2.data_dir.as_deref(), Some(dir.path()));
        assert_eq!(g2.rate_per_sec, 0.5);
        assert!(g2.no_doc_cache);
        assert!(a.local_http);
        assert_eq!(a.transport, crate::config::Transport::Http);
        assert_eq!(a.listen.port(), 9001);
        assert_eq!(a.public_url.as_deref(), Some("https://t.example"));
        assert_eq!(
            a.export_dir.as_deref(),
            Some(dir.path().join("exp").as_path())
        );
    }

    #[test]
    fn layout_paths() {
        let dir = tempfile::tempdir().unwrap();
        let l = Layout::resolve(Some(dir.path()), Some(&dir.path().join("bin"))).unwrap();
        assert_eq!(l.exe(), dir.path().join("bin").join(EXE_NAME));
        assert_eq!(l.log_file(), dir.path().join("logs").join("server.log"));
        assert_eq!(
            run_log_file(Some(dir.path())),
            Some(dir.path().join("logs").join("server.log"))
        );
        let r = Registration::new(&l).unwrap();
        assert_eq!(r.args[0], "--data-dir");
        assert_eq!(r.args[2..], ["service".to_string(), "run".to_string()]);
    }

    #[test]
    fn install_file_replaces_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src-bin");
        fs::write(&src, b"new").unwrap();
        let dst = dir.path().join("bin").join("sudact-mcp-rs");
        install_file(&src, &dst).unwrap();
        fs::write(&src, b"newer").unwrap();
        install_file(&src, &dst).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"newer");
        // Тот же файл — без копирования.
        install_file(&dst, &dst).unwrap();
        cleanup_bin_dir(dst.parent().unwrap());
        let names: Vec<_> = fs::read_dir(dst.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["sudact-mcp-rs".to_string()]);
    }
}
