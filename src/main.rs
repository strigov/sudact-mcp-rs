//! `sudact-mcp-rs`: MCP-сервер для поиска судебной практики РФ на sudact.ru.

use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::Duration;

use clap::Parser;
use sudact_mcp::config::{Cli, Command, LogFormat, ServiceAction};
use sudact_mcp::service::logfile::{self, RotatingFile};
use sudact_mcp::service::{ConfigError, EXIT_CONFIG, exit_code_for_config_error};
use tracing_subscriber::EnvFilter;

fn init_logging(format: LogFormat, file: Option<&Path>) {
    // Журнал — в stderr: в режиме stdio stdout занят протоколом MCP. Под
    // автозапуском (`service run`) stderr смотреть некому — журнал в файл.
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let mut file_err = None;
    if let Some(path) = file {
        match RotatingFile::open(path, logfile::DEFAULT_LIMIT) {
            Ok(f) => {
                let builder = tracing_subscriber::fmt()
                    .with_env_filter(filter)
                    .with_writer(Mutex::new(f))
                    .with_target(false)
                    .with_ansi(false);
                match format {
                    LogFormat::Json => builder.json().flatten_event(true).init(),
                    LogFormat::Text => builder.init(),
                }
                return;
            }
            Err(e) => file_err = Some(format!("журнал {} не открыт: {e}", path.display())),
        }
    }
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(false)
        .with_ansi(std::io::stderr().is_terminal());
    match format {
        LogFormat::Json => builder.json().flatten_event(true).init(),
        LogFormat::Text => builder.init(),
    }
    if let Some(e) = file_err {
        tracing::warn!("{e}");
    }
}

/// Сколько ждать фоновые задачи при выходе.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

fn main() -> ExitCode {
    // До разбора и до запуска потоков: значения из форм настроек клиентов
    // (`.mcpb`, плагин Claude Code) бывают пустыми или неподставленными.
    let env_warnings = sudact_mcp::config::sanitize_env();
    let cli = Cli::parse();
    let log_file = match &cli.command {
        Command::Service(s) if matches!(s.action, ServiceAction::Run) => {
            sudact_mcp::service::run_log_file(cli.global.data_dir.as_deref())
        }
        _ => None,
    };
    init_logging(cli.global.log_format, log_file.as_deref());
    for w in env_warnings {
        tracing::warn!("{w}");
    }
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("ошибка: среда выполнения tokio не запустилась: {e}");
            return ExitCode::FAILURE;
        }
    };
    let res = rt.block_on(sudact_mcp::cli::run(cli));
    // Не ждать без срока: блокирующее чтение stdin (транспорт stdio) отменить
    // нельзя, и при обычном сбросе среды процесс висел бы после SIGTERM, пока
    // клиент не закроет канал.
    rt.shutdown_timeout(SHUTDOWN_GRACE);
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ошибка: {e:#}");
            if log_file.is_some() {
                tracing::error!("{e:#}");
            }
            if e.downcast_ref::<ConfigError>().is_some() {
                // `service run` под службой: код, при котором она не
                // перезапускает процесс впустую.
                ExitCode::from(if log_file.is_some() {
                    exit_code_for_config_error()
                } else {
                    EXIT_CONFIG
                })
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
