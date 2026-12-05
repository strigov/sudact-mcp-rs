//! macOS: LaunchAgent пользователя (`launchctl bootstrap gui/<uid>`).
//!
//! `RunAtLoad` — запуск при входе; `KeepAlive.SuccessfulExit = false` —
//! перезапуск после ненулевого кода выхода (не чаще `ThrottleInterval`).
//! Ранние ошибки, до открытия журнала, launchd пишет в `launchd.err.log`.
//!
//! macOS 13+ при установке показывает уведомление «Добавлены объекты для
//! фоновой работы», а в «Системных настройках → Основные → Объекты входа»
//! объект можно выключить: тогда launchd его не запускает (docs/chatgpt.md).

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::path::Path;

/// Метка задания launchd.
pub const LABEL: &str = "io.github.strigov.sudact-mcp-rs";

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Текст plist задания.
pub fn plist(program: &str, args: &[String], data_dir: &str, err_log: &str) -> String {
    let mut argv = format!("    <string>{}</string>\n", xml_escape(program));
    for a in args {
        argv.push_str(&format!("    <string>{}</string>\n", xml_escape(a)));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{argv}  </array>
  <key>WorkingDirectory</key>
  <string>{wd}</string>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ThrottleInterval</key>
  <integer>30</integer>
  <key>ProcessType</key>
  <string>Standard</string>
  <key>StandardErrorPath</key>
  <string>{err}</string>
</dict>
</plist>
"#,
        label = LABEL,
        wd = xml_escape(data_dir),
        err = xml_escape(err_log),
    )
}

/// Путь plist в домашнем каталоге.
/// Файл, куда launchd пишет stderr процесса.
pub const ERR_LOG: &str = "launchd.err.log";
/// Предел `launchd.err.log`: файл открывает launchd, ротировать его нечем,
/// поэтому `service run` обрезает его при запуске.
pub const ERR_LOG_LIMIT: u64 = 1024 * 1024;

/// Обрезает `launchd.err.log`, если он вырос больше предела.
pub fn trim_err_log(log_dir: &Path) {
    let p = log_dir.join(ERR_LOG);
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > ERR_LOG_LIMIT)
        && let Ok(f) = std::fs::OpenOptions::new().write(true).open(&p)
    {
        let _ = f.set_len(0);
    }
}

pub fn plist_path(home: &Path) -> std::path::PathBuf {
    home.join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist"))
}

#[cfg(target_os = "macos")]
mod imp {
    use std::fs;
    use std::process::{Command, Output};
    use std::time::Duration;

    use anyhow::{Context, bail};

    use super::{LABEL, plist, plist_path};
    use crate::service::{Registered, Registration, Started, path_str};

    fn home() -> anyhow::Result<std::path::PathBuf> {
        super::super::home().context("не задан HOME")
    }

    fn domain() -> String {
        // SAFETY: getuid без аргументов и без побочных эффектов.
        format!("gui/{}", unsafe { libc::getuid() })
    }

    fn target() -> String {
        format!("{}/{LABEL}", domain())
    }

    fn launchctl(args: &[&str]) -> anyhow::Result<Output> {
        Command::new("launchctl")
            .args(args)
            .output()
            .context("не запустился launchctl")
    }

    fn stderr(o: &Output) -> String {
        let mut s = String::from_utf8_lossy(&o.stderr).trim().to_string();
        if s.is_empty() {
            s = String::from_utf8_lossy(&o.stdout).trim().to_string();
        }
        s
    }

    pub fn install(reg: &Registration, start: bool) -> anyhow::Result<Started> {
        let path = plist_path(&home()?);
        let dir = path.parent().context("каталог LaunchAgents")?;
        fs::create_dir_all(dir).with_context(|| format!("не создан {}", dir.display()))?;
        fs::create_dir_all(&reg.log_dir)?;
        let text = plist(
            path_str(&reg.program)?,
            &reg.args,
            path_str(&reg.data_dir)?,
            path_str(&reg.log_dir.join(super::ERR_LOG))?,
        );
        let tmp = dir.join(format!(".{LABEL}.plist.tmp"));
        fs::write(&tmp, text).with_context(|| format!("не записан {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| format!("не записан {}", path.display()))?;
        if !start {
            return Ok(Started::Skipped);
        }
        let plist = path_str(&path)?;
        // Выключенное ранее задание launchd не загрузит.
        let _ = launchctl(&["enable", &target()]);
        for attempt in 0..2 {
            let o = launchctl(&["bootstrap", &domain(), plist])?;
            if o.status.success() {
                return Ok(Started::Now);
            }
            let err = stderr(&o);
            if o.status.code() == Some(125) || err.contains("125:") {
                return Ok(Started::Deferred(
                    "Сеанс без входа в графический интерфейс (SSH?): сервер запустится при следующем входе в систему.".into(),
                ));
            }
            if attempt == 0 {
                // Прежнее задание ещё выгружается.
                let _ = launchctl(&["bootout", &target()]);
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            bail!(
                "launchctl bootstrap: {err}. Проверьте «Системные настройки → Основные → Объекты входа»: sudact-mcp-rs должен быть включён"
            );
        }
        unreachable!()
    }

    pub fn preflight() -> anyhow::Result<()> {
        Ok(())
    }

    pub fn stop() -> anyhow::Result<()> {
        let o = launchctl(&["bootout", &target()])?;
        if o.status.success() {
            // bootout возвращается, когда процесс завершён; запас на освобождение порта.
            std::thread::sleep(Duration::from_millis(300));
        }
        Ok(())
    }

    pub fn uninstall() -> anyhow::Result<bool> {
        stop()?;
        let path = plist_path(&home()?);
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e).with_context(|| format!("не удалён {}", path.display())),
        }
    }

    pub fn query() -> anyhow::Result<Registered> {
        let path = plist_path(&home()?);
        if !path.exists() {
            return Ok(Registered::No);
        }
        let loaded = launchctl(&["print", &target()])?.status.success();
        Ok(Registered::Yes(if loaded {
            format!("launchd, {}", path.display())
        } else {
            format!(
                "{} есть, но launchd задание не загрузил: включите sudact-mcp-rs в «Системные настройки → Основные → Объекты входа» и выполните service install ещё раз",
                path.display()
            )
        }))
    }
}

#[cfg(target_os = "macos")]
pub use imp::{install, preflight, query, stop, uninstall};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_escapes_and_lists_arguments() {
        let p = plist(
            "/Users/a&b/.local/bin/sudact-mcp-rs",
            &[
                "--data-dir".into(),
                "/Users/a&b/Library/Application Support/sudact-mcp-rs".into(),
                "service".into(),
                "run".into(),
            ],
            "/Users/a&b/Library/Application Support/sudact-mcp-rs",
            "/tmp/<err>.log",
        );
        assert!(p.contains("<string>/Users/a&amp;b/.local/bin/sudact-mcp-rs</string>"));
        assert!(p.contains("<string>--data-dir</string>\n    <string>/Users/a&amp;b/Library/Application Support/sudact-mcp-rs</string>\n    <string>service</string>\n    <string>run</string>\n  </array>"));
        assert!(p.contains("<string>/tmp/&lt;err&gt;.log</string>"));
        assert!(p.contains(&format!("<string>{LABEL}</string>")));
        assert!(p.contains("<key>SuccessfulExit</key>\n    <false/>"));
        assert!(!p.contains("a&b"));
    }

    #[test]
    fn plist_location() {
        assert_eq!(
            plist_path(Path::new("/Users/u")),
            Path::new("/Users/u/Library/LaunchAgents/io.github.strigov.sudact-mcp-rs.plist")
        );
    }
}
