//! Слой MCP: обработчик `rmcp`, инструменты, представление ответа, инструкции,
//! скилл, промпты (architecture.md, 8, 10, 11).
//!
//! Слой тонкий: разбор аргументов, вызов сценария (`services`, `sampling`),
//! представление ответа. Обработчик написан вручную, без макросов `rmcp`:
//! список инструментов отдаётся с долгим сроком кэширования (макрос даёт
//! `ttlMs: 0`), а ответ собирается без обёртки `Json<T>`, которая дублирует
//! JSON в текст.
//!
//! Устройство:
//!
//! - [`server`] — [`SudactMcp`] и реализация `ServerHandler`;
//! - [`backend`] — типаж [`Backend`]: источник ответов инструментов (фасады
//!   `Services` и `Sampler` либо подделка в тестах);
//! - [`tools`] — перечень инструментов, группы, аннотации, схемы;
//! - [`call`] — вызов инструмента: аргументы, срок диалога, ход выполнения, ошибки;
//! - [`render`] — текстовое представление ответов и потолок размера;
//! - [`acts`] — акт как ресурс `sudact://act/{section}/{doc_id}`;
//! - [`skills`] — скилл из встроенных файлов: расширение скиллов и ресурсы `skill://`;
//! - [`prompts`] — промпты MCP.

pub mod acts;
pub mod backend;
pub mod call;
pub mod prompts;
pub mod render;
pub mod server;
pub mod skills;
pub mod tools;

use std::time::Duration;

pub use backend::Backend;
pub use server::{McpConfig, SudactMcp, profile_from_arg};
pub use tools::ToolKind;

/// Имя сервера в `serverInfo`.
pub const SERVER_NAME: &str = "sudact-mcp-rs";

/// Заголовок сервера в `serverInfo.title`.
pub const SERVER_TITLE: &str = "sudact — практика нижестоящих судов РФ";

/// Предел длины `instructions`: Claude Code обрезает их на 4 096 символах (research.md, 5.2).
pub const INSTRUCTIONS_MAX_CHARS: usize = 4096;

/// Потолок размера текста ответа инструмента (architecture.md, 8.2).
pub const MAX_RESPONSE_CHARS: usize = 40_000;

/// Срок, за который диалоговый инструмент обязан ответить (architecture.md, 11).
pub const DIALOGUE_DEADLINE: Duration = Duration::from_secs(60);

/// Период уведомлений о ходе выполнения, если клиент прислал `progressToken`.
pub const PROGRESS_INTERVAL: Duration = Duration::from_secs(10);

/// Срок кэширования неизменных списков (инструменты, промпты, ресурсы, скилл,
/// `server/discover`): они меняются только с версией сервера или его настройкой.
pub const LIST_TTL_MS: u64 = 24 * 60 * 60 * 1000;

/// Срок кэширования прочитанного акта (`resources/read` для `sudact://act/…`):
/// текст акта не меняется, но версия разбора может обновиться.
pub const ACT_TTL_MS: u64 = 60 * 60 * 1000;
