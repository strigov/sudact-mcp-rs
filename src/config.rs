//! Командная строка и переменные окружения (architecture.md, 4; docs/operations.md).
//!
//! Все пределы, которые защищают источник (частота, суточный потолок, бюджет
//! задания), задаются только здесь — владельцем сервера. Модель их поднять не может.

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

/// MCP-сервер для поиска судебной практики РФ на sudact.ru.
#[derive(Debug, Parser)]
#[command(name = "sudact-mcp-rs", version, about, long_about = None)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,
    #[command(subcommand)]
    pub command: Command,
}

/// Общие настройки всех команд.
#[derive(Debug, Clone, Args)]
pub struct GlobalArgs {
    /// Каталог данных (файл SQLite). Без него — хранилище в памяти.
    #[arg(long, env = "SUDACT_DATA_DIR", global = true)]
    pub data_dir: Option<PathBuf>,

    /// Формат журнала (пишется в stderr).
    #[arg(long, env = "SUDACT_LOG_FORMAT", value_enum, default_value_t = LogFormat::Text, global = true)]
    pub log_format: LogFormat,

    /// Прокси для запросов к sudact (на случай блокировки адреса сервера).
    #[arg(long, env = "SUDACT_UPSTREAM_PROXY", global = true)]
    pub upstream_proxy: Option<String>,

    /// Заголовок User-Agent для sudact (по умолчанию — честное имя проекта).
    #[arg(long, env = "SUDACT_USER_AGENT", global = true)]
    pub user_agent: Option<String>,

    /// Средняя частота запросов к sudact, запросов в секунду.
    #[arg(
        long,
        env = "SUDACT_RATE_PER_SEC",
        default_value_t = 1.0,
        global = true
    )]
    pub rate_per_sec: f64,

    /// Суточный потолок запросов к sudact (architecture.md, 5.7).
    #[arg(long, env = "SUDACT_DAILY_CAP", default_value_t = 3000, global = true)]
    pub daily_cap: u32,

    /// Предел запросов на одно задание сбора выборки (architecture.md, 9.1а).
    #[arg(
        long,
        env = "SUDACT_JOB_MAX_REQUESTS",
        default_value_t = 300,
        global = true
    )]
    pub job_max_requests: u32,

    /// Отключить кэш текстов актов на диске.
    #[arg(long, env = "SUDACT_NO_DOC_CACHE", global = true)]
    pub no_doc_cache: bool,

    /// Справочники фильтров из файла вместо встроенных.
    #[arg(long, env = "SUDACT_DICTS_FILE", global = true)]
    pub dicts_file: Option<PathBuf>,

    /// Включить запасной синхронный путь поиска (`/раздел/?…`), если сайт сменит схему.
    #[arg(long, env = "SUDACT_SYNC_FALLBACK", global = true)]
    pub sync_fallback: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LogFormat {
    Text,
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Transport {
    Stdio,
    Http,
}

/// Профиль совместной работы (casuslegal-synergy.md, 3.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum ProfileArg {
    #[default]
    None,
    Casuslegal,
    Consultant,
}

/// Группа инструментов (architecture.md, 8.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ValueEnum)]
pub enum ToolGroup {
    /// Поиск, акт, дело, суд, фильтры.
    Core,
    /// Кандидаты и выборки.
    Stats,
    /// Состояние и методика.
    Service,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Запустить MCP-сервер.
    Serve(ServeArgs),
    /// Поиск из командной строки (для отладки).
    Search(SearchArgs),
    /// Прочитать акт из командной строки.
    Get(GetArgs),
    /// Пересобрать справочники фильтров с форм разделов сайта.
    BuildDicts(BuildDictsArgs),
    /// Снять эталонные страницы с живого сайта в каталог.
    CaptureFixtures(CaptureArgs),
    /// Проверить разбор на живом сайте: один известный поиск и один акт (канарейка).
    Doctor(DoctorArgs),
    /// Задания сбора выборки (по базе службы: нужен `--data-dir`).
    Jobs(JobsArgs),
    /// Напечатать SHA-256 токена для SUDACT_TOKEN_HASHES (токен — аргументом или из stdin).
    HashToken(HashTokenArgs),
}

#[derive(Debug, Clone, Args)]
pub struct ServeArgs {
    #[arg(long, value_enum, default_value_t = Transport::Stdio)]
    pub transport: Transport,

    /// Адрес для HTTP.
    #[arg(long, env = "SUDACT_LISTEN", default_value = "127.0.0.1:8787")]
    pub listen: SocketAddr,

    /// Публичное имя сервера (для проверки Host и Origin); можно несколько.
    #[arg(
        long = "public-host",
        env = "SUDACT_PUBLIC_HOSTS",
        value_delimiter = ','
    )]
    pub public_hosts: Vec<String>,

    #[arg(long, env = "SUDACT_PROFILE", value_enum, default_value_t = ProfileArg::None)]
    pub profile: ProfileArg,

    /// Группы инструментов.
    #[arg(long, env = "SUDACT_TOOLS", value_enum, value_delimiter = ',', default_values_t = [ToolGroup::Core, ToolGroup::Stats, ToolGroup::Service])]
    pub tools: Vec<ToolGroup>,

    /// Текст instructions из файла вместо встроенного текста профиля.
    #[arg(long, env = "SUDACT_INSTRUCTIONS_FILE")]
    pub instructions_file: Option<PathBuf>,

    /// Публиковать outputSchema и отвечать со structuredContent. По умолчанию
    /// выключено: клиенты отдают модели JSON вместо компактного текста ответа.
    #[arg(long, env = "SUDACT_STRUCTURED_OUTPUT")]
    pub structured_output: bool,

    /// SHA-256 (hex) токенов Bearer для `/mcp`, через запятую.
    #[arg(
        long,
        env = "SUDACT_TOKEN_HASHES",
        value_delimiter = ',',
        hide_env_values = true
    )]
    pub token_hashes: Vec<String>,

    /// Секрет пути `/c/<секрет>/mcp` для claude.ai и телефона (64 hex-символа).
    #[arg(long, env = "SUDACT_SECRET_PATH", hide_env_values = true)]
    pub secret_path: Option<String>,

    /// Разрешить `/mcp` без токена. Только для локальной отладки на 127.0.0.1.
    #[arg(long)]
    pub insecure_no_auth: bool,
}

#[derive(Debug, Clone, Args)]
pub struct SearchArgs {
    /// Раздел или `all`.
    #[arg(long, default_value = "all")]
    pub scope: String,
    #[arg(long)]
    pub query: Option<String>,
    #[arg(long)]
    pub article: Option<String>,
    #[arg(long)]
    pub case_number: Option<String>,
    #[arg(long)]
    pub date_from: Option<String>,
    #[arg(long)]
    pub date_to: Option<String>,
    #[arg(long)]
    pub area: Option<String>,
    #[arg(long)]
    pub court: Option<String>,
    #[arg(long)]
    pub judge: Option<String>,
    #[arg(long)]
    pub instance: Option<String>,
    #[arg(long)]
    pub limit: Option<u32>,
    /// Вывести JSON вместо текста.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct GetArgs {
    /// Ссылка на акт или его идентификатор.
    pub url_or_id: String,
    #[arg(long)]
    pub section: Option<String>,
    /// full, head или operative.
    #[arg(long, default_value = "full")]
    pub view: String,
    #[arg(long)]
    pub find: Option<String>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct BuildDictsArgs {
    /// Куда записать справочники.
    #[arg(long, default_value = "assets/dicts/sudact_dicts.json")]
    pub out: PathBuf,
}

#[derive(Debug, Clone, Args)]
pub struct CaptureArgs {
    /// Каталог для страниц (будет создан).
    #[arg(long)]
    pub out: PathBuf,
}

#[derive(Debug, Clone, Args)]
pub struct DoctorArgs {
    /// Записать результат в хранилище (виден в `sudact_status`). Нужен `--data-dir`.
    #[arg(long)]
    pub record: bool,
}

#[derive(Debug, Clone, Args)]
pub struct JobsArgs {
    #[command(subcommand)]
    pub action: JobsAction,
}

#[derive(Debug, Clone, Subcommand)]
pub enum JobsAction {
    /// Список заданий.
    List,
    /// Отменить задание.
    Cancel { job_id: String },
    /// Удалить задание целиком.
    Delete { job_id: String },
}

#[derive(Debug, Clone, Args)]
pub struct HashTokenArgs {
    /// Токен; без аргумента читается из stdin.
    pub token: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_serve() {
        let c = Cli::try_parse_from([
            "sudact-mcp-rs",
            "serve",
            "--transport",
            "http",
            "--public-host",
            "a.example,b.example",
            "--tools",
            "core,service",
            "--profile",
            "casuslegal",
        ])
        .unwrap();
        match c.command {
            Command::Serve(s) => {
                assert_eq!(s.transport, Transport::Http);
                assert_eq!(s.public_hosts, vec!["a.example", "b.example"]);
                assert_eq!(s.tools, vec![ToolGroup::Core, ToolGroup::Service]);
                assert_eq!(s.profile, ProfileArg::Casuslegal);
            }
            other => panic!("{other:?}"),
        }
    }

    /// `structuredContent` по умолчанию выключен и включается флагом.
    #[test]
    fn structured_output_flag() {
        let serve = |args: &[&str]| match Cli::try_parse_from(args).unwrap().command {
            Command::Serve(s) => s,
            other => panic!("{other:?}"),
        };
        // Переменная окружения в этом процессе не задана: проверяется только флаг.
        if std::env::var_os("SUDACT_STRUCTURED_OUTPUT").is_none() {
            assert!(!serve(&["sudact-mcp-rs", "serve"]).structured_output);
        }
        assert!(serve(&["sudact-mcp-rs", "serve", "--structured-output"]).structured_output);
        let arg = Cli::command()
            .find_subcommand("serve")
            .and_then(|c| {
                c.get_arguments()
                    .find(|a| a.get_id() == "structured_output")
                    .and_then(|a| a.get_env())
                    .map(|e| e.to_os_string())
            })
            .expect("переменная окружения флага");
        assert_eq!(arg, "SUDACT_STRUCTURED_OUTPUT");
    }
}
