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

/// Строка PowerShell в одинарных кавычках.
pub fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Аргумент `powershell -EncodedCommand`: base64 от UTF-16LE.
pub fn ps_encode(script: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for ch in bytes.chunks(3) {
        let n = (ch[0] as u32) << 16
            | (*ch.get(1).unwrap_or(&0) as u32) << 8
            | *ch.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= ch.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Сценарий PowerShell: убрать каталог из PATH пользователя (как его добавил
/// `install.ps1`, с сохранением REG_EXPAND_SZ). Код выхода 10 — убран.
pub fn ps_remove_from_path(dir: &str) -> String {
    format!(
        r#"$d = {d}.TrimEnd('\')
$k = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
if (-not $k) {{ exit 0 }}
try {{
  $cur = [string]$k.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
  $all = @($cur -split ';')
  $keep = @($all | Where-Object {{ $_.TrimEnd('\') -ne $d }})
  if ($keep.Count -ne $all.Count) {{
    $k.SetValue('Path', ($keep -join ';'), [Microsoft.Win32.RegistryValueKind]::ExpandString)
    [Environment]::SetEnvironmentVariable('SUDACT_INSTALL_REFRESH', $null, 'User')
    exit 10
  }}
}} finally {{ $k.Close() }}
"#,
        d = ps_quote(dir)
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

    fn powershell(script: &str) -> std::io::Result<Command> {
        let mut c = Command::new("powershell.exe");
        c.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
            &super::ps_encode(script),
        ])
        .creation_flags(CREATE_NO_WINDOW);
        Ok(c)
    }

    /// Убирает каталог из PATH пользователя; `true`, если он там был.
    pub fn remove_from_user_path(dir: &std::path::Path) -> anyhow::Result<bool> {
        let o = powershell(&super::ps_remove_from_path(path_str(dir)?))?
            .output()
            .context("не запустился powershell")?;
        match o.status.code() {
            Some(10) => Ok(true),
            Some(0) => Ok(false),
            _ => bail!("PATH не изменён: {}", text(&o)),
        }
    }

    /// Запущенную программу Windows удалить не даёт, но переименовать —
    /// да. Файл переносится во временный каталог (если он на другом диске —
    /// в `.sudact-mcp-rs-….old` рядом), а удаляет его отдельный процесс
    /// PowerShell, когда эта программа завершится; он же удаляет каталог
    /// программы, если тот остался пустым.
    pub fn remove_running_exe(f: &std::path::Path) -> anyhow::Result<()> {
        let hex = crate::export::random_hex(6).context("случайное имя")?;
        let dir = f.parent().context("каталог программы")?;
        let mut tmp = std::env::temp_dir().join(format!("sudact-mcp-rs-{hex}.old"));
        if fs::rename(f, &tmp).is_err() {
            tmp = dir.join(format!(".sudact-mcp-rs-{hex}.old"));
            fs::rename(f, &tmp).with_context(|| format!("не переименован {}", f.display()))?;
        }
        let script = format!(
            "$p = {pid}; try {{ Wait-Process -Id $p -Timeout 60 -ErrorAction SilentlyContinue }} catch {{}}\nStart-Sleep -Milliseconds 500\nRemove-Item -LiteralPath {f} -Force -ErrorAction SilentlyContinue\nif (-not (Get-ChildItem -LiteralPath {d} -Force -ErrorAction SilentlyContinue)) {{ Remove-Item -LiteralPath {d} -Force -ErrorAction SilentlyContinue }}\n",
            pid = std::process::id(),
            f = super::ps_quote(path_str(&tmp)?),
            d = super::ps_quote(path_str(dir)?)
        );
        // Не ждём: файл удалится после выхода; не удалится — останется во
        // временном каталоге, который чистит Windows.
        let _ = powershell(&script).and_then(|mut c| c.spawn());
        Ok(())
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
pub use imp::{
    install, preflight, query, remove_from_user_path, remove_running_exe, stop, uninstall,
};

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
    fn powershell_helpers() {
        assert_eq!(ps_quote("C:\\O'Neil"), "'C:\\O''Neil'");
        // [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes('exit 10'))
        assert_eq!(ps_encode("exit 10"), "ZQB4AGkAdAAgADEAMAA=");
        assert_eq!(ps_encode("ab"), "YQBiAA==");
        let s = ps_remove_from_path(r"C:\Users\Иван\AppData\Local\Programs\sudact-mcp-rs");
        assert!(s.starts_with(
            r"$d = 'C:\Users\Иван\AppData\Local\Programs\sudact-mcp-rs'.TrimEnd('\')"
        ));
        assert!(s.contains("ExpandString"));
    }

    #[test]
    fn task_names_differ_by_user() {
        assert_eq!(task_name("ivan"), "sudact-mcp-rs ivan");
    }
}
