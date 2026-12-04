//! Скрипт запуска плагина `scripts/launch` (architecture.md, 12.4) без сети:
//! бинарник сервера заменён заглушкой, выпуск лежит в каталоге и читается через `file://`,
//! а `uname`, `cygpath` и `powershell.exe` подменены заглушками в `PATH`.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

const LINUX_TARGET: &str = "x86_64-unknown-linux-musl";
const WINDOWS_TARGET: &str = "x86_64-pc-windows-msvc";

/// Заглушка сервера: печатает аргументы и то, что дошло до него из окружения.
const FAKE_SERVER: &str = r#"#!/bin/sh
echo "args=$*"
echo "local_http=${SUDACT_LOCAL_HTTP-<unset>}"
echo "profile=${SUDACT_PROFILE-<unset>}"
echo "public_url=${SUDACT_PUBLIC_URL-<unset>}"
echo "data_dir=${SUDACT_DATA_DIR-<unset>}"
"#;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn plugin_version() -> String {
    let text = fs::read_to_string(repo().join(".claude-plugin/plugin.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    v["version"].as_str().unwrap().to_owned()
}

fn write_exec(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Каталог заглушек: `uname` отвечает за заданную ОС.
fn stubs(dir: &Path, os: &str) -> PathBuf {
    let stubs = dir.join("stubs");
    write_exec(
        &stubs.join("uname"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in -s) echo '{os}' ;; -m) echo x86_64 ;; *) echo '{os}' ;; esac\n"
        ),
    );
    stubs
}

fn launch(stubs: &Path) -> Command {
    let mut c = Command::new("sh");
    c.arg(repo().join("scripts/launch"));
    for v in [
        "SUDACT_BINARY",
        "SUDACT_RELEASE_BASE_URL",
        "SUDACT_PROFILE",
        "SUDACT_LOCAL_HTTP",
        "SUDACT_PUBLIC_URL",
        "SUDACT_DATA_DIR",
        "CLAUDE_PLUGIN_DATA",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "LOCALAPPDATA",
    ] {
        c.env_remove(v);
    }
    let path = std::env::var("PATH").unwrap_or_default();
    c.env("PATH", format!("{}:{path}", stubs.display()));
    c
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// Время изменения в далёком прошлом (POSIX `touch -t`).
fn make_old(p: &Path) {
    let st = Command::new("touch")
        .args(["-t", "202001010000"])
        .arg(p)
        .status()
        .unwrap();
    assert!(st.success());
}

fn age(p: &Path) -> Duration {
    let m = fs::metadata(p).unwrap().modified().unwrap();
    SystemTime::now().duration_since(m).unwrap_or_default()
}

fn has(cmd: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {cmd} >/dev/null 2>&1")])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[test]
fn settings_reach_server_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let stubs = stubs(dir.path(), "Linux");
    let server = dir.path().join("server");
    write_exec(&server, FAKE_SERVER);

    // Неподставленные шаблоны и пустые значения приводит в порядок сервер
    // (src/config.rs, sanitize_env); скрипт их не судит и запуск не срывает.
    let o = launch(&stubs)
        .env("SUDACT_BINARY", &server)
        .env("SUDACT_LOCAL_HTTP", "${user_config.local_http}")
        .env("SUDACT_PROFILE", "casuslegal")
        .env("SUDACT_PUBLIC_URL", "")
        .arg("--extra")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    let s = stdout(&o);
    assert!(s.contains("args=serve --extra"), "{s}");
    assert!(s.contains("local_http=${user_config.local_http}"), "{s}");
    assert!(s.contains("profile=casuslegal"), "{s}");
    assert!(s.lines().any(|l| l == "public_url="), "{s}");
}

#[test]
fn data_dir_defaults_to_plugin_data_or_xdg() {
    let dir = tempfile::tempdir().unwrap();
    let stubs = stubs(dir.path(), "Linux");
    let server = dir.path().join("server");
    write_exec(&server, FAKE_SERVER);

    // Плагин Claude Code: каталог данных плагина.
    let data = dir.path().join("plugin-data");
    let o = launch(&stubs)
        .env("SUDACT_BINARY", &server)
        .env("CLAUDE_PLUGIN_DATA", &data)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(
        stdout(&o).contains(&format!("data_dir={}/data", data.display())),
        "{}",
        stdout(&o)
    );

    // Без плагина: каталог по правилам ОС.
    let xdg = dir.path().join("xdg");
    let o = launch(&stubs)
        .env("SUDACT_BINARY", &server)
        .env("XDG_DATA_HOME", &xdg)
        .output()
        .unwrap();
    assert!(
        stdout(&o).contains(&format!("data_dir={}/sudact-mcp-rs", xdg.display())),
        "{}",
        stdout(&o)
    );

    // Явный каталог не трогается.
    let o = launch(&stubs)
        .env("SUDACT_BINARY", &server)
        .env("CLAUDE_PLUGIN_DATA", &data)
        .env("SUDACT_DATA_DIR", "/srv/x")
        .output()
        .unwrap();
    assert!(stdout(&o).contains("data_dir=/srv/x"), "{}", stdout(&o));
}

#[test]
fn git_bash_path_does_not_come_from_powershell_stdout() {
    let version = plugin_version();
    let dir = tempfile::tempdir().unwrap();
    let stubs = stubs(dir.path(), "MINGW64_NT-10.0-19045");
    // cygpath -u/-w: путь как есть.
    write_exec(
        &stubs.join("cygpath"),
        "#!/bin/sh\nshift\nprintf '%s\\n' \"$1\"\n",
    );
    let server = dir.path().join("server");
    write_exec(&server, FAKE_SERVER);
    // powershell.exe: «скачивает» бинарник в кэш и, как Windows PowerShell 5.1, печатает
    // путь в кодовой странице 866 («Иван» = 88 A2 A0 AD) — для sh это негодные байты.
    let calls = dir.path().join("ps-calls");
    write_exec(
        &stubs.join("powershell.exe"),
        &format!(
            "#!/bin/sh\necho call >> '{calls}'\n\
             d=\"$CLAUDE_PLUGIN_DATA/bin/{version}/{WINDOWS_TARGET}\"\n\
             mkdir -p \"$d\" && cp '{server}' \"$d/sudact-mcp-rs.exe\" || exit 1\n\
             printf 'C:\\\\Users\\\\\\210\\242\\240\\255\\\\sudact-mcp-rs.exe\\r\\n'\n",
            calls = calls.display(),
            server = server.display(),
        ),
    );
    let data = dir.path().join("Иван").join("data");

    let o = launch(&stubs)
        .env("CLAUDE_PLUGIN_DATA", &data)
        .arg("--x")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("args=serve --x"), "{}", stdout(&o));
    assert!(
        data.join(format!("bin/{version}/{WINDOWS_TARGET}/sudact-mcp-rs.exe"))
            .is_file()
    );

    // Второй запуск берёт бинарник из кэша, PowerShell не нужен.
    let o = launch(&stubs)
        .env("CLAUDE_PLUGIN_DATA", &data)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(fs::read_to_string(&calls).unwrap().lines().count(), 1);

    // Без CLAUDE_PLUGIN_DATA — кэш в LOCALAPPDATA, как в launch.ps1.
    let local = dir
        .path()
        .join("Пользователь")
        .join("AppData")
        .join("Local");
    let cached = local.join(format!(
        "sudact-mcp-rs/cache/bin/{version}/{WINDOWS_TARGET}/sudact-mcp-rs.exe"
    ));
    write_exec(&cached, FAKE_SERVER);
    let o = launch(&stubs).env("LOCALAPPDATA", &local).output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("args=serve"), "{}", stdout(&o));

    // launch.ps1 не справился — понятная ошибка, а не запуск мусорного пути.
    write_exec(&stubs.join("powershell.exe"), "#!/bin/sh\nexit 1\n");
    let o = launch(&stubs)
        .env("CLAUDE_PLUGIN_DATA", dir.path().join("empty"))
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("launch.ps1 не подготовил бинарник"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn cached_start_keeps_recent_versions_and_drops_stale() {
    let version = plugin_version();
    let dir = tempfile::tempdir().unwrap();
    let stubs = stubs(dir.path(), "Linux");
    let data = dir.path().join("data");
    let bin_root = data.join("bin");
    let current = bin_root.join(&version);
    write_exec(
        &current.join(LINUX_TARGET).join("sudact-mcp-rs"),
        FAKE_SERVER,
    );
    make_old(&current);
    // Версия, которой только что пользовалась другая открытая сессия, и давно забытая.
    let recent = bin_root.join("0.0.0-recent");
    fs::create_dir_all(recent.join(LINUX_TARGET)).unwrap();
    let stale = bin_root.join("0.0.0-stale");
    fs::create_dir_all(stale.join(LINUX_TARGET)).unwrap();
    make_old(&stale);
    let tmp = bin_root.join(".tmp.neighbour");
    fs::create_dir_all(&tmp).unwrap();
    make_old(&tmp);

    let o = launch(&stubs)
        .env("CLAUDE_PLUGIN_DATA", &data)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("args=serve"), "{}", stdout(&o));
    assert!(
        age(&current) < Duration::from_secs(24 * 3600),
        "запуск из кэша отмечает каталог своей версии"
    );
    assert!(recent.is_dir(), "недавно использованная версия удалена");
    assert!(!stale.exists(), "давно забытая версия осталась");
    assert!(tmp.is_dir(), "временный каталог соседнего запуска удалён");
}

#[test]
fn fresh_install_does_not_delete_version_in_use() {
    if !has("curl") || !has("tar") || !(has("sha256sum") || has("shasum")) {
        eprintln!("пропуск: нужны curl, tar и sha256sum/shasum");
        return;
    }
    let version = plugin_version();
    let dir = tempfile::tempdir().unwrap();
    let stubs = stubs(dir.path(), "Linux");

    // Выпуск в каталоге: архив и SHA256SUMS, как их собирает release.yml.
    let name = format!("sudact-mcp-rs-{version}-{LINUX_TARGET}");
    let release = dir.path().join("release");
    write_exec(&release.join(&name).join("sudact-mcp-rs"), FAKE_SERVER);
    let archive = format!("{name}.tar.gz");
    let st = Command::new("tar")
        .current_dir(&release)
        .args(["-czf", &archive, &name])
        .status()
        .unwrap();
    assert!(st.success());
    let sum = Command::new("sh")
        .current_dir(&release)
        .args([
            "-c",
            &format!(
                "(sha256sum '{archive}' 2>/dev/null || shasum -a 256 '{archive}') > SHA256SUMS"
            ),
        ])
        .status()
        .unwrap();
    assert!(sum.success());

    let data = dir.path().join("data");
    let bin_root = data.join("bin");
    let previous = bin_root.join("0.0.0-previous");
    write_exec(
        &previous.join(LINUX_TARGET).join("sudact-mcp-rs"),
        FAKE_SERVER,
    );
    let stale = bin_root.join("0.0.0-stale");
    fs::create_dir_all(stale.join(LINUX_TARGET)).unwrap();
    make_old(&stale);

    let o = launch(&stubs)
        .env("CLAUDE_PLUGIN_DATA", &data)
        .env(
            "SUDACT_RELEASE_BASE_URL",
            format!("file://{}", release.display()),
        )
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("args=serve"), "{}", stdout(&o));
    assert!(
        bin_root
            .join(&version)
            .join(LINUX_TARGET)
            .join("sudact-mcp-rs")
            .is_file()
    );
    assert!(
        previous.join(LINUX_TARGET).join("sudact-mcp-rs").is_file(),
        "бинарник версии, которой пользуются открытые сессии, удалён"
    );
    assert!(!stale.exists(), "давно забытая версия осталась");
}
