//! Windows: задача Планировщика «при входе пользователя» (`schtasks /XML`).
//!
//! Задача своего пользователя с `InteractiveToken` регистрируется без прав
//! администратора. Она запускает `sudact-mcp-rs-bg.exe`: это программа без
//! консоли, иначе при каждом входе открывалось бы окно. Она уже без окна
//! запускает сервер и перезапускает его после сбоя. Перезапуск средствами
//! Планировщика (`RestartOnFailure`) срабатывает только когда задачу не удалось
//! запустить, а не после ненулевого кода выхода.
//!
//! Питание от батареи задачу не останавливает, срок работы не ограничен
//! (`ExecutionTimeLimit = PT0S`), приоритет обычный (4; по умолчанию у задач 7).

#![cfg_attr(not(windows), allow(dead_code))]

/// Имя задачи: у каждого пользователя компьютера своя.
pub fn task_name(user: &str) -> String {
    format!("sudact-mcp-rs {user}")
}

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

/// Аргумент командной строки Windows по правилам `CommandLineToArgvW`.
pub fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in a.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            c => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// XML задачи.
pub fn task_xml(user_id: &str, program: &str, args: &[String], workdir: &str) -> String {
    let line = args
        .iter()
        .map(|a| quote_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>sudact-mcp-rs: local MCP server for ChatGPT (docs/chatgpt.md)</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
      <Delay>PT10S</Delay>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>3</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{program}</Command>
      <Arguments>{args}</Arguments>
      <WorkingDirectory>{workdir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        user = xml_escape(user_id),
        program = xml_escape(program),
        args = xml_escape(&line),
        workdir = xml_escape(workdir),
    )
}

/// UTF-16LE с BOM: в такой кодировке `schtasks /XML` читает файл задачи.
pub fn utf16le_bom(s: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE];
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

#[cfg(windows)]
mod imp {
    use std::fs;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Output};
    use std::time::Duration;

    use anyhow::{Context, bail};

    use super::{task_name, task_xml, utf16le_bom};
    use crate::service::{Registered, Registration, Started, path_str};

    /// Без окна консоли для самого schtasks.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn user() -> anyhow::Result<(String, String)> {
        let name = std::env::var("USERNAME").context("не задан USERNAME")?;
        let id = match std::env::var("USERDOMAIN") {
            Ok(d) if !d.is_empty() => format!("{d}\\{name}"),
            _ => name.clone(),
        };
        Ok((task_name(&name), id))
    }

    fn schtasks(args: &[&str]) -> anyhow::Result<Output> {
        Command::new("schtasks")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .context("не запустился schtasks")
    }

    fn text(o: &Output) -> String {
        // schtasks пишет в кодовой странице консоли: кириллица может исказиться.
        let mut s = String::from_utf8_lossy(&o.stderr).trim().to_string();
        if s.is_empty() {
            s = String::from_utf8_lossy(&o.stdout).trim().to_string();
        }
        s
    }

    pub fn install(reg: &Registration, start: bool) -> anyhow::Result<Started> {
        let (name, id) = user()?;
        let xml = task_xml(
            &id,
            path_str(&reg.program)?,
            &reg.args,
            path_str(&reg.data_dir)?,
        );
        fs::create_dir_all(&reg.data_dir)?;
        let file = reg.data_dir.join(".task.xml");
        fs::write(&file, utf16le_bom(&xml))
            .with_context(|| format!("не записан {}", file.display()))?;
        let o = schtasks(&["/Create", "/TN", &name, "/XML", path_str(&file)?, "/F"]);
        let _ = fs::remove_file(&file);
        let o = o?;
        if !o.status.success() {
            bail!(
                "schtasks /Create (код {}): {}",
                o.status.code().unwrap_or(-1),
                text(&o)
            );
        }
        if !start {
            return Ok(Started::Skipped);
        }
        let o = schtasks(&["/Run", "/TN", &name])?;
        if !o.status.success() {
            bail!("schtasks /Run: {}", text(&o));
        }
        Ok(Started::Now)
    }

    pub fn preflight() -> anyhow::Result<()> {
        Ok(())
    }

    pub fn stop() -> anyhow::Result<()> {
        let (name, _) = user()?;
        let o = schtasks(&["/End", "/TN", &name])?;
        if o.status.success() {
            // Процессы задачи завершаются не мгновенно; файлы освобождаются следом.
            std::thread::sleep(Duration::from_millis(1500));
        }
        Ok(())
    }

    pub fn uninstall() -> anyhow::Result<bool> {
        let (name, _) = user()?;
        if !schtasks(&["/Query", "/TN", &name])?.status.success() {
            return Ok(false);
        }
        stop()?;
        let o = schtasks(&["/Delete", "/TN", &name, "/F"])?;
        if !o.status.success() {
            bail!("schtasks /Delete: {}", text(&o));
        }
        Ok(true)
    }

    pub fn query() -> anyhow::Result<Registered> {
        let (name, _) = user()?;
        Ok(if schtasks(&["/Query", "/TN", &name])?.status.success() {
            Registered::Yes(format!("задача Планировщика «{name}»"))
        } else {
            Registered::No
        })
    }
}

#[cfg(windows)]
pub use imp::{install, preflight, query, stop, uninstall};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argument_quoting() {
        assert_eq!(quote_arg("run"), "run");
        assert_eq!(quote_arg(""), "\"\"");
        assert_eq!(
            quote_arg(r"C:\Users\Иван Петров\AppData\Local\sudact-mcp-rs\data"),
            r#""C:\Users\Иван Петров\AppData\Local\sudact-mcp-rs\data""#
        );
        assert_eq!(quote_arg(r"C:\a b\"), r#""C:\a b\\""#);
        assert_eq!(quote_arg(r#"a"b"#), r#""a\"b""#);
    }

    #[test]
    fn xml_has_required_settings() {
        let x = task_xml(
            r"PC\Иван",
            r"C:\Users\Иван\AppData\Local\Programs\sudact-mcp-rs\sudact-mcp-rs-bg.exe",
            &[
                "--data-dir".into(),
                r"C:\Users\Иван\AppData\Local\sudact-mcp-rs\data".into(),
                "service".into(),
                "run".into(),
            ],
            r"C:\Users\Иван\AppData\Local\sudact-mcp-rs\data",
        );
        assert_eq!(x.matches(r"<UserId>PC\Иван</UserId>").count(), 2);
        assert!(x.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(x.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(x.contains("<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"));
        assert!(x.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(x.contains(
            r"<Arguments>--data-dir C:\Users\Иван\AppData\Local\sudact-mcp-rs\data service run</Arguments>"
        ));
        let b = utf16le_bom("<a/>");
        assert_eq!(&b[..4], &[0xFF, 0xFE, b'<', 0]);
    }

    #[test]
    fn task_names_differ_by_user() {
        assert_eq!(task_name("ivan"), "sudact-mcp-rs ivan");
    }
}
