//! Linux: служба systemd пользователя (`systemctl --user`).
//!
//! Запускается при входе пользователя и останавливается с последним его
//! сеансом. Чтобы сервер работал и без входа, нужен `loginctl enable-linger`
//! (docs/chatgpt.md). Журнал ранних ошибок — `journalctl --user -u sudact-mcp-rs`.

#![cfg_attr(any(not(unix), target_os = "macos"), allow(dead_code))]

/// Имя модуля systemd.
pub const UNIT: &str = "sudact-mcp-rs.service";

/// Слово командной строки systemd: в кавычках, `\` и `"` экранируются, `%` и
/// `$` удваиваются (спецификаторы и подстановка переменных).
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Текст модуля.
pub fn unit(program: &str, args: &[String]) -> String {
    let mut exec = quote(program);
    for a in args {
        exec.push(' ');
        exec.push_str(&quote(a));
    }
    format!(
        "[Unit]
Description=sudact-mcp-rs: local MCP server for ChatGPT and other remote clients
Documentation=https://github.com/strigov/sudact-mcp-rs/blob/main/docs/chatgpt.md

[Service]
Type=simple
ExecStart={exec}
Restart=on-failure
RestartSec=10
RestartPreventExitStatus={code}

[Install]
WantedBy=default.target
",
        code = crate::service::EXIT_CONFIG
    )
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use std::fs;
    use std::path::PathBuf;
    use std::process::{Command, Output};

    use anyhow::{Context, bail};

    use super::{UNIT, unit};
    use crate::service::{Registered, Registration, Started, env_path, home, path_str};

    fn unit_path() -> anyhow::Result<PathBuf> {
        let base = env_path("XDG_CONFIG_HOME")
            .or_else(|| Some(home()?.join(".config")))
            .context("не задан HOME")?;
        Ok(base.join("systemd/user").join(UNIT))
    }

    /// `systemctl --user …`. Без `XDG_RUNTIME_DIR` (su, некоторые сеансы SSH)
    /// systemctl не находит менеджер пользователя — подставляем обычный путь.
    fn systemctl(args: &[&str]) -> anyhow::Result<Output> {
        let mut c = Command::new("systemctl");
        c.arg("--user").args(args);
        if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            // SAFETY: getuid без аргументов и без побочных эффектов.
            let dir = PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }));
            if dir.is_dir() {
                c.env("XDG_RUNTIME_DIR", dir);
            }
        }
        c.output().context("не запустился systemctl")
    }

    fn check(o: Output, what: &str) -> anyhow::Result<Output> {
        if o.status.success() {
            return Ok(o);
        }
        bail!(
            "systemctl --user {what}: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        )
    }

    pub fn preflight() -> anyhow::Result<()> {
        let o = systemctl(&["show-environment"]);
        if o.as_ref().is_ok_and(|o| o.status.success()) {
            return Ok(());
        }
        let why = match o {
            Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
            Err(e) => format!("{e:#}"),
        };
        bail!(
            "менеджер служб пользователя systemd недоступен ({why}). Без systemd (WSL, контейнер) запускайте сервер сами: sudact-mcp-rs service run"
        )
    }

    pub fn install(reg: &Registration, start: bool) -> anyhow::Result<Started> {
        let path = unit_path()?;
        let dir = path.parent().context("каталог модулей")?;
        fs::create_dir_all(dir).with_context(|| format!("не создан {}", dir.display()))?;
        let tmp = dir.join(format!(".{UNIT}.tmp"));
        fs::write(&tmp, unit(path_str(&reg.program)?, &reg.args))
            .with_context(|| format!("не записан {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| format!("не записан {}", path.display()))?;
        check(systemctl(&["daemon-reload"])?, "daemon-reload")?;
        check(systemctl(&["enable", UNIT])?, "enable")?;
        if !start {
            return Ok(Started::Skipped);
        }
        let _ = systemctl(&["reset-failed", UNIT]);
        check(systemctl(&["restart", UNIT])?, "restart")?;
        Ok(Started::Now)
    }

    pub fn stop() -> anyhow::Result<()> {
        if unit_path()?.exists() {
            let _ = systemctl(&["stop", UNIT]);
        }
        Ok(())
    }

    pub fn uninstall() -> anyhow::Result<bool> {
        let path = unit_path()?;
        if !path.exists() {
            return Ok(false);
        }
        let _ = systemctl(&["disable", "--now", UNIT]);
        fs::remove_file(&path).with_context(|| format!("не удалён {}", path.display()))?;
        let _ = systemctl(&["daemon-reload"]);
        let _ = systemctl(&["reset-failed", UNIT]);
        Ok(true)
    }

    pub fn query() -> anyhow::Result<Registered> {
        let path = unit_path()?;
        if !path.exists() {
            return Ok(Registered::No);
        }
        let word = |args: &[&str]| {
            systemctl(args)
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default()
        };
        let enabled = word(&["is-enabled", UNIT]);
        let active = word(&["is-active", UNIT]);
        Ok(Registered::Yes(format!(
            "systemd --user {UNIT}: {enabled}, {active}; журнал ранних ошибок — journalctl --user -u {UNIT}"
        )))
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub use imp::{install, preflight, query, stop, uninstall};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(quote("/home/u/.local/bin/x"), "\"/home/u/.local/bin/x\"");
        assert_eq!(quote(r#"a "b" \c"#), r#""a \"b\" \\c""#);
        assert_eq!(quote("100% $HOME"), "\"100%% $$HOME\"");
    }

    #[test]
    fn unit_text() {
        let u = unit(
            "/home/u/.local/bin/sudact-mcp-rs",
            &[
                "--data-dir".into(),
                "/home/u/.local/share/sudact-mcp-rs".into(),
                "service".into(),
                "run".into(),
            ],
        );
        assert!(u.contains(
            "ExecStart=\"/home/u/.local/bin/sudact-mcp-rs\" \"--data-dir\" \"/home/u/.local/share/sudact-mcp-rs\" \"service\" \"run\"\n"
        ));
        assert!(u.contains("Restart=on-failure\n"));
        assert!(u.contains("RestartPreventExitStatus=78\n"));
        assert!(u.contains("WantedBy=default.target\n"));
    }
}
