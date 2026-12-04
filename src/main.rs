//! `sudact-mcp-rs`: MCP-сервер для поиска судебной практики РФ на sudact.ru.

use std::io::IsTerminal;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use sudact_mcp::config::{Cli, LogFormat};
use tracing_subscriber::EnvFilter;

fn init_logging(format: LogFormat) {
    // Журнал — только в stderr: в режиме stdio stdout занят протоколом MCP.
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(false)
        .with_ansi(std::io::stderr().is_terminal());
    match format {
        LogFormat::Json => builder.json().flatten_event(true).init(),
        LogFormat::Text => builder.init(),
    }
}

/// Сколько ждать фоновые задачи при выходе.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_logging(cli.global.log_format);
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
            ExitCode::FAILURE
        }
    }
}
