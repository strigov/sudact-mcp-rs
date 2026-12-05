//! `sudact-mcp-rs-bg.exe`: запуск сервера из автозапуска Windows без окна.
//!
//! Задача Планировщика, запускающая консольную программу, открывает окно
//! консоли при каждом входе. Эта программа собрана без консоли (подсистема
//! windows): она запускает лежащий рядом `sudact-mcp-rs.exe` со своими
//! аргументами (`--data-dir <каталог> service run`) с флагом CREATE_NO_WINDOW
//! и перезапускает его после сбоя с растущей паузой (1 с … 60 с; после 10 минут
//! работы — снова с 1 с). Код 0 (штатная остановка) и 78 (ошибка настройки)
//! перезапуска не вызывают.
//!
//! Себя она включает в объект задания с KILL_ON_JOB_CLOSE: когда задачу
//! останавливают или процесс гибнет, сервер завершается вместе с ним. Второй
//! экземпляр (мьютекс `Local\sudact-mcp-rs-bg`) сразу выходит.
//!
//! stderr сервера (ранние ошибки и паника) — в `<каталог>\logs\stderr.log`;
//! обычный журнал сервер пишет сам в `logs\server.log` (src/service/logfile.rs).

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::ExitCode;

#[cfg(not(windows))]
fn main() -> ExitCode {
    eprintln!(
        "sudact-mcp-rs-bg нужен только в Windows; здесь используйте `sudact-mcp-rs service install`"
    );
    ExitCode::from(2)
}

#[cfg(windows)]
fn main() -> ExitCode {
    win::main()
}

#[cfg(windows)]
mod win {
    use std::ffi::OsString;
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, ExitCode, Stdio};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentProcess};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const EXIT_CONFIG: i32 = 78;
    const MAX_DELAY: Duration = Duration::from_secs(60);
    const HEALTHY_RUN: Duration = Duration::from_secs(600);
    const STDERR_LIMIT: u64 = 1024 * 1024;

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// Мьютекс единственного экземпляра в сеансе; `None`, если он уже занят.
    fn single_instance() -> Option<HANDLE> {
        let name = wide("Local\\sudact-mcp-rs-bg");
        // SAFETY: имя — строка UTF-16 с нулём на конце; атрибуты по умолчанию.
        let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        // SAFETY: без аргументов.
        let err = unsafe { GetLastError() };
        if h.is_null() {
            // Мьютекс не создать — работаем без защиты от второго экземпляра:
            // второй сервер всё равно не займёт тот же порт.
            return Some(h);
        }
        if err == ERROR_ALREADY_EXISTS {
            return None;
        }
        Some(h)
    }

    /// Объект задания, который убивает всех своих при закрытии последнего
    /// дескриптора; в него входит этот процесс, а с ним и дочерние.
    fn kill_children_with_me() {
        // SAFETY: создание безымянного объекта задания с атрибутами по умолчанию.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return;
        }
        // SAFETY: структура из целых чисел; нули — допустимое значение.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: указатель и размер — на локальную структуру нужного типа.
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok != 0 {
            // SAFETY: дескрипторы действительны; дескриптор задания живёт до конца процесса.
            unsafe { AssignProcessToJobObject(job, GetCurrentProcess()) };
        }
    }

    /// Значение `--data-dir` из аргументов.
    fn data_dir(args: &[OsString]) -> Option<PathBuf> {
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if a == "--data-dir" {
                return it.next().map(PathBuf::from);
            }
            if let Some(v) = a.to_str().and_then(|s| s.strip_prefix("--data-dir=")) {
                return Some(PathBuf::from(v));
            }
        }
        None
    }

    fn stderr_file(log_dir: Option<&Path>, note: &str) -> Stdio {
        let Some(dir) = log_dir else {
            return Stdio::null();
        };
        let path = dir.join("stderr.log");
        let _ = fs::create_dir_all(dir);
        if fs::metadata(&path).is_ok_and(|m| m.len() > STDERR_LIMIT) {
            let _ = fs::remove_file(&path);
        }
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(mut f) => {
                let _ = writeln!(f, "[sudact-mcp-rs-bg] {note}");
                Stdio::from(f)
            }
            Err(_) => Stdio::null(),
        }
    }

    pub fn main() -> ExitCode {
        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        let Some(_mutex) = single_instance() else {
            return ExitCode::SUCCESS;
        };
        kill_children_with_me();
        let exe = match std::env::current_exe() {
            Ok(p) => p.with_file_name("sudact-mcp-rs.exe"),
            Err(_) => return ExitCode::FAILURE,
        };
        let log_dir = data_dir(&args).map(|d| d.join("logs"));
        let mut delay = Duration::from_secs(1);
        loop {
            let t0 = Instant::now();
            let status = Command::new(&exe)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(stderr_file(log_dir.as_deref(), "запуск сервера"))
                .creation_flags(CREATE_NO_WINDOW)
                .status();
            let note = match &status {
                Ok(s) => match s.code() {
                    Some(0) => return ExitCode::SUCCESS,
                    Some(EXIT_CONFIG) => {
                        let _ = stderr_file(
                            log_dir.as_deref(),
                            "ошибка настройки (код 78): перезапуска не будет",
                        );
                        return ExitCode::from(EXIT_CONFIG as u8);
                    }
                    Some(c) => format!("сервер завершился с кодом {c}"),
                    None => "сервер завершился без кода".to_string(),
                },
                Err(e) => format!("не запустился {}: {e}", exe.display()),
            };
            if t0.elapsed() >= HEALTHY_RUN {
                delay = Duration::from_secs(1);
            }
            let _ = stderr_file(
                log_dir.as_deref(),
                &format!("{note}; перезапуск через {} с", delay.as_secs()),
            );
            std::thread::sleep(delay);
            delay = (delay * 2).min(MAX_DELAY);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn finds_data_dir() {
            let a: Vec<OsString> = ["--data-dir", r"C:\d", "service", "run"]
                .iter()
                .map(OsString::from)
                .collect();
            assert_eq!(data_dir(&a), Some(PathBuf::from(r"C:\d")));
            let b: Vec<OsString> = vec!["--data-dir=C:\\e".into()];
            assert_eq!(data_dir(&b), Some(PathBuf::from(r"C:\e")));
            assert_eq!(data_dir(&[]), None);
        }
    }
}
