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
    /// Выгрузить акты в папку на диске, как `sudact_export` (доставка файлами).
    Export(ExportArgs),
    /// Напечатать SHA-256 токена для SUDACT_TOKEN_HASHES (токен — аргументом или из stdin).
    HashToken(HashTokenArgs),
    /// Напечатать ссылку для коннектора в локальном HTTP-режиме (`--local-http`):
    /// её вставляют в настройки claude.ai или ChatGPT. Секрет — из каталога данных.
    ShareUrl(ShareUrlArgs),
    /// Автозапуск сервера для ChatGPT и других клиентов через туннель
    /// (docs/chatgpt.md): установить, снять, проверить.
    Service(ServiceArgs),
}

#[derive(Debug, Clone, Args)]
pub struct ServiceArgs {
    #[command(subcommand)]
    pub action: ServiceAction,
}

#[derive(Debug, Clone, Subcommand)]
pub enum ServiceAction {
    /// Установить или обновить: скопировать бинарник в постоянное место,
    /// сохранить настройки, включить запуск при входе в систему и запустить.
    /// Повторный вызов меняет только заданные настройки.
    Install(ServiceInstallArgs),
    /// Снять автозапуск и удалить установленный бинарник.
    Uninstall(ServiceUninstallArgs),
    /// Состояние: установлен ли автозапуск, отвечает ли сервер, ссылка коннектора.
    Status,
    /// Запуск из автозапуска с настройками из service.json (вызывает служба).
    #[command(hide = true)]
    Run,
}

#[derive(Debug, Clone, Args)]
pub struct ServiceInstallArgs {
    /// Адрес туннеля (https://…); пустая строка убирает его.
    #[arg(long)]
    pub public_url: Option<String>,
    /// Петлевой адрес HTTP-режима (по умолчанию 127.0.0.1:8787).
    #[arg(long)]
    pub listen: Option<SocketAddr>,
    /// Каталог выгрузок по ссылке (по умолчанию <каталог данных>/exports).
    #[arg(long)]
    pub export_dir: Option<PathBuf>,
    /// Куда положить бинарник (по умолчанию ~/.local/bin или
    /// %LOCALAPPDATA%\Programs\sudact-mcp-rs).
    #[arg(long)]
    pub bin_dir: Option<PathBuf>,
    /// Не запускать сейчас: сервер запустится при следующем входе.
    #[arg(long)]
    pub no_start: bool,
    /// Туннель, который служба запускает и держит сама: `ngrok` (адрес туннеля
    /// берётся из ngrok) или `none`.
    #[arg(long, value_enum)]
    pub tunnel: Option<TunnelArg>,
    /// Путь к программе ngrok, если её нет в PATH.
    #[arg(long)]
    pub ngrok_path: Option<PathBuf>,
    /// Забыть сохранённые параметры сервера (`--upstream-proxy`,
    /// `--rate-per-sec` и другие) и взять только заданные сейчас.
    #[arg(long)]
    pub reset_server_options: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TunnelArg {
    /// ngrok с постоянным dev-доменом аккаунта.
    Ngrok,
    /// Туннель запускается отдельно (Tailscale Funnel, Cloudflare и другие).
    None,
}

#[derive(Debug, Clone, Args)]
pub struct ServiceUninstallArgs {
    /// Удалить и каталог данных (секрет ссылки, кэш, задания выборки).
    #[arg(long)]
    pub purge: bool,
    /// Каталог бинарника, если он задавался при установке.
    #[arg(long)]
    pub bin_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Args)]
pub struct ShareUrlArgs {
    /// Адрес туннеля (https://…). Без него — адрес на этом компьютере.
    #[arg(long, env = "SUDACT_PUBLIC_URL")]
    pub public_url: Option<String>,
    /// Адрес HTTP-режима.
    #[arg(long, env = "SUDACT_LISTEN", default_value = "127.0.0.1:8787")]
    pub listen: SocketAddr,
    /// Секрет пути, если он задан явно, а не создан сервером.
    #[arg(long, env = "SUDACT_SECRET_PATH", hide_env_values = true)]
    pub secret_path: Option<String>,
}

/// Переменные окружения сервера, которые могут прийти из форм настроек
/// клиентов (`.mcpb`, плагин Claude Code) и которые [`sanitize_env`] приводит
/// в порядок до разбора.
pub const FORM_ENV_VARS: &[&str] = &[
    "SUDACT_DATA_DIR",
    "SUDACT_EXPORT_DIR",
    "SUDACT_PROFILE",
    "SUDACT_LOCAL_HTTP",
    "SUDACT_PUBLIC_URL",
    "SUDACT_LISTEN",
    "SUDACT_UPSTREAM_PROXY",
    "SUDACT_TOOLS",
    "SUDACT_LOG_FORMAT",
];

/// Значение считается отсутствующим: пустое, из пробелов или неподставленный
/// шаблон клиента (`${user_config.…}`).
pub fn is_blank_env(v: &str) -> bool {
    let v = v.trim();
    v.is_empty() || (v.starts_with("${") && v.ends_with('}'))
}

/// Что сделать с переменной окружения перед разбором.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvFix {
    /// Оставить как есть.
    Keep,
    /// Убрать: действует значение по умолчанию. С предупреждением, если есть.
    Remove(Option<String>),
    /// Заменить приведённым значением.
    Set(String),
}

/// Решение по одной переменной: пустое значение и неподставленный шаблон
/// убираются, пробелы по краям срезаются. Неизвестный профиль из свободного
/// поля формы — предупреждение и профиль `none`, а не отказ запуска: иначе
/// клиент покажет лишь «сервер не запустился».
pub fn fix_env_value(name: &str, v: &str) -> EnvFix {
    if is_blank_env(v) {
        return EnvFix::Remove(None);
    }
    let t = v.trim();
    if name == "SUDACT_PROFILE" && ProfileArg::from_str(t, true).is_err() {
        return EnvFix::Remove(Some(format!(
            "SUDACT_PROFILE: неизвестный профиль «{t}», беру none (допустимо: none, casuslegal)"
        )));
    }
    if t == v {
        EnvFix::Keep
    } else {
        EnvFix::Set(t.to_string())
    }
}

/// Приводит в порядок переменные из [`FORM_ENV_VARS`] ([`fix_env_value`]).
/// Возвращает предупреждения для журнала: он к этому моменту ещё не настроен.
///
/// Вызывать только в начале `main`, до запуска других потоков.
pub fn sanitize_env() -> Vec<String> {
    let mut warnings = Vec::new();
    for name in FORM_ENV_VARS {
        let Some(v) = std::env::var_os(name) else {
            continue;
        };
        match fix_env_value(name, &v.to_string_lossy()) {
            EnvFix::Keep => {}
            // SAFETY (оба вызова): функция вызывается из `main` до создания
            // других потоков, окружение никто не читает одновременно.
            EnvFix::Remove(w) => {
                unsafe { std::env::remove_var(name) };
                warnings.extend(w);
            }
            EnvFix::Set(s) => unsafe { std::env::set_var(name, s) },
        }
    }
    warnings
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

    /// Профиль совместной работы. Регистр не важен: значение приходит и из
    /// форм настроек клиентов (`.mcpb`, плагин Claude Code).
    #[arg(
        long,
        env = "SUDACT_PROFILE",
        value_enum,
        ignore_case = true,
        default_value_t = ProfileArg::None
    )]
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

    /// Локальный HTTP-режим для туннеля (architecture.md, 12.5): HTTP только на
    /// петлевом адресе, секрет пути создаётся сам и хранится в каталоге данных.
    /// При `--transport stdio` HTTP поднимается в том же процессе, рядом со stdio.
    #[arg(long, env = "SUDACT_LOCAL_HTTP")]
    pub local_http: bool,

    /// Разрешить `/mcp` без токена. Только для локальной отладки на 127.0.0.1.
    #[arg(long)]
    pub insecure_no_auth: bool,

    /// Каталог выгрузок `sudact_export`. При stdio в нём создаётся папка набора
    /// (по умолчанию ./sudact-export относительно рабочего каталога процесса);
    /// по HTTP в нём лежат выгрузки по ссылке (по умолчанию <data-dir>/exports,
    /// без каталога данных — sudact-mcp-rs-exports во временном каталоге).
    #[arg(long, env = "SUDACT_EXPORT_DIR")]
    pub export_dir: Option<PathBuf>,

    /// Внешний адрес сервера, например https://mcp.example.ru или адрес туннеля:
    /// для ссылок на выгрузки (HTTP) и ссылки коннектора (`--local-http`). Его имя
    /// разрешено в `Host` и `Origin`. По умолчанию — https://<первый --public-host>.
    #[arg(long, env = "SUDACT_PUBLIC_URL")]
    pub public_url: Option<String>,

    /// Срок жизни выгрузки по ссылке, часов (1–168).
    #[arg(
        long,
        env = "SUDACT_EXPORT_TTL_HOURS",
        default_value_t = 24,
        value_parser = clap::value_parser!(u64).range(1..=168)
    )]
    pub export_ttl_hours: u64,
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
    /// Вид производства: civil, criminal, kas, koap.
    #[arg(long)]
    pub proceeding: Option<String>,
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
    /// Продолжить с next_cursor, сохранив остальные параметры поиска.
    #[arg(long)]
    pub cursor: Option<String>,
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
    /// Слово или фраза для поиска фрагментов в акте.
    #[arg(long)]
    pub find: Option<String>,
    /// Требовать границы слов по краям фразы.
    #[arg(long, requires = "find")]
    pub whole_word: bool,
    /// Начало чтения или поиска --find в символах, начиная с нуля.
    #[arg(long)]
    pub offset: Option<usize>,
    /// Размер окна --view full в символах (от 1 до 30000).
    #[arg(long)]
    pub max_chars: Option<usize>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct ExportArgs {
    /// Ссылки на акты sudact или doc_id (до 30).
    pub items: Vec<String>,
    /// Раздел для голых doc_id: regular, magistrate, arbitral, vsrf, law.
    #[arg(long)]
    pub section: Option<String>,
    /// Номер задания выборки вместо списка актов (нужен --data-dir службы).
    #[arg(long)]
    pub job: Option<String>,
    /// full (по умолчанию) или operative.
    #[arg(long)]
    pub text: Option<String>,
    /// md (по умолчанию) или txt.
    #[arg(long)]
    pub format: Option<String>,
    /// Имя набора: [a-z0-9._-], до 60 символов.
    #[arg(long)]
    pub name: Option<String>,
    /// Каталог, в котором создаётся папка набора.
    #[arg(long)]
    pub out: PathBuf,
    /// Вывести JSON вместо текста.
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
    /// Удалить задание целиком — вместе с его выгрузками по ссылке.
    Delete {
        job_id: String,
        /// Каталог выгрузок службы по ссылке; по умолчанию — <data-dir>/exports.
        #[arg(long, env = "SUDACT_EXPORT_DIR")]
        export_dir: Option<PathBuf>,
    },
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

    #[test]
    fn parses_export_and_export_settings() {
        let c = Cli::try_parse_from([
            "sudact-mcp-rs",
            "export",
            "--section",
            "regular",
            "--text",
            "operative",
            "--format",
            "txt",
            "--name",
            "set",
            "--out",
            "/tmp/out",
            "T13cdsfA411P",
            "https://sudact.ru/arbitral/doc/AbCdEf12/",
        ])
        .unwrap();
        match c.command {
            Command::Export(e) => {
                assert_eq!(e.items.len(), 2);
                assert_eq!(e.section.as_deref(), Some("regular"));
                assert_eq!(e.text.as_deref(), Some("operative"));
                assert_eq!(e.format.as_deref(), Some("txt"));
                assert_eq!(e.out, PathBuf::from("/tmp/out"));
                assert!(e.job.is_none());
            }
            other => panic!("{other:?}"),
        }
        // --out обязателен.
        assert!(Cli::try_parse_from(["sudact-mcp-rs", "export", "x"]).is_err());
        let serve = |args: &[&str]| match Cli::try_parse_from(args).unwrap().command {
            Command::Serve(s) => s,
            other => panic!("{other:?}"),
        };
        if std::env::var_os("SUDACT_EXPORT_TTL_HOURS").is_none() {
            assert_eq!(serve(&["sudact-mcp-rs", "serve"]).export_ttl_hours, 24);
        }
        let s = serve(&[
            "sudact-mcp-rs",
            "serve",
            "--export-dir",
            "out",
            "--public-url",
            "https://mcp.example.ru",
            "--export-ttl-hours",
            "48",
        ]);
        assert_eq!(s.export_dir, Some(PathBuf::from("out")));
        assert_eq!(s.public_url.as_deref(), Some("https://mcp.example.ru"));
        assert_eq!(s.export_ttl_hours, 48);
        for bad in ["0", "169"] {
            assert!(
                Cli::try_parse_from(["sudact-mcp-rs", "serve", "--export-ttl-hours", bad]).is_err()
            );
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

    /// Значения из форм настроек клиентов: пустые и неподставленные убираются,
    /// пробелы срезаются, неизвестный профиль — предупреждение, а не отказ.
    #[test]
    fn form_env_values() {
        assert!(is_blank_env(""));
        assert!(is_blank_env("  "));
        assert!(is_blank_env("${user_config.public_url}"));
        assert!(!is_blank_env("https://x.example"));
        assert_eq!(fix_env_value("SUDACT_PROFILE", ""), EnvFix::Remove(None));
        assert_eq!(fix_env_value("SUDACT_PROFILE", "none"), EnvFix::Keep);
        assert_eq!(fix_env_value("SUDACT_PROFILE", "CasusLegal"), EnvFix::Keep);
        assert_eq!(
            fix_env_value("SUDACT_PROFILE", " casuslegal "),
            EnvFix::Set("casuslegal".into())
        );
        assert!(matches!(
            fix_env_value("SUDACT_PROFILE", "consultant"),
            EnvFix::Remove(Some(_))
        ));
        match fix_env_value("SUDACT_PROFILE", "Касус") {
            EnvFix::Remove(Some(w)) => assert!(w.contains("беру none"), "{w}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(fix_env_value("SUDACT_DATA_DIR", "/Data"), EnvFix::Keep);
        assert_eq!(
            fix_env_value("SUDACT_DATA_DIR", " /Data "),
            EnvFix::Set("/Data".into())
        );
    }

    /// Профиль — без учёта регистра; `--local-http` и `share-url` разбираются.
    #[test]
    fn local_install_args() {
        match Cli::try_parse_from(["sudact-mcp-rs", "serve", "--profile", "CasusLegal"])
            .unwrap()
            .command
        {
            Command::Serve(s) => assert_eq!(s.profile, ProfileArg::Casuslegal),
            other => panic!("{other:?}"),
        }
        match Cli::try_parse_from(["sudact-mcp-rs", "serve", "--local-http"])
            .unwrap()
            .command
        {
            Command::Serve(s) => assert!(s.local_http),
            other => panic!("{other:?}"),
        }
        match Cli::try_parse_from([
            "sudact-mcp-rs",
            "share-url",
            "--public-url",
            "https://t.example",
        ])
        .unwrap()
        .command
        {
            Command::ShareUrl(a) => {
                assert_eq!(a.public_url.as_deref(), Some("https://t.example"));
            }
            other => panic!("{other:?}"),
        }
    }
}
