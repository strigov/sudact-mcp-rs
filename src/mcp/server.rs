//! [`SudactMcp`] — обработчик MCP сервера и его настройка.
//!
//! Обработчик дешёвый в клонировании: всё общее лежит за одним `Arc`. HTTP-слой
//! без состояния вызывает фабрику на каждый запрос, поэтому обработчик
//! создаётся один раз при запуске и в фабрике только клонируется:
//!
//! ```ignore
//! let mcp = SudactMcp::new(services, sampler, cfg);
//! let app = http::router(move || Ok(mcp.clone()), &http_cfg, ready, ct);
//! ```
//!
//! Протокол: обслуживаются все версии, которые знает SDK, обеих эпох —
//! `2024-11-05` … `2025-11-25` через `initialize` и `2026-07-28` без состояния
//! (версия и возможности клиента в `_meta` каждого запроса). Неизменные списки
//! (`tools/list`, `prompts/list`, `resources/list`, `skills/*`, `resources/read`,
//! `server/discover`) отдаются с `ttlMs` = 24 ч и `cacheScope: public`; для
//! клиентов прежней эпохи SDK сам убирает эти поля.
//!
//! Вызов выключенного или неизвестного инструмента — ошибка протокола `-32602`
//! «tool not found», как у маршрутизатора инструментов SDK и по спецификации MCP;
//! выключенный инструмент неотличим от несуществующего.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, DiscoverResult, GetPromptRequestParams,
    GetPromptResponse, GetSkillRequestParams, GetSkillResult, Implementation, ListPromptsResult,
    ListResourceTemplatesResult, ListResourcesResult, ListSkillsResult, ListToolsResult,
    PaginatedRequestParams, ProtocolVersion, ReadResourceDirectoryRequestParams,
    ReadResourceDirectoryResult, ReadResourceRequestParams, ReadResourceResponse,
    ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};

use super::backend::{Backend, Facades};
use super::call::{self, CallEnv};
use super::render::char_len;
use super::skills::skill_set;
use super::tools::ToolSet;
use super::{
    DIALOGUE_DEADLINE, INSTRUCTIONS_MAX_CHARS, LIST_TTL_MS, MAX_RESPONSE_CHARS, PROGRESS_INTERVAL,
    SERVER_NAME, SERVER_TITLE, prompts,
};
use crate::assets::{self, Profile};
use crate::config::{ProfileArg, ToolGroup};
use crate::sampling::Sampler;
use crate::services::Services;

/// Настройка слоя MCP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpConfig {
    /// Профиль совместной работы: выбирает текст `instructions`.
    pub profile: Profile,
    /// Включённые группы инструментов (`--tools`).
    pub tools: Vec<ToolGroup>,
    /// Текст `instructions` из файла (`--instructions-file`) вместо встроенного.
    pub instructions_override: Option<String>,
}

impl Default for McpConfig {
    fn default() -> Self {
        McpConfig {
            profile: Profile::None,
            tools: vec![ToolGroup::Core, ToolGroup::Stats, ToolGroup::Service],
            instructions_override: None,
        }
    }
}

/// Профиль из аргумента командной строки.
pub fn profile_from_arg(p: ProfileArg) -> Profile {
    match p {
        ProfileArg::None => Profile::None,
        ProfileArg::Casuslegal => Profile::Casuslegal,
        ProfileArg::Consultant => Profile::Consultant,
    }
}

/// Обработчик MCP сервера `sudact-mcp-rs`.
#[derive(Clone)]
pub struct SudactMcp {
    inner: Arc<Inner>,
}

#[derive(Clone)]
struct Inner {
    env: CallEnv,
    tools: Arc<ToolSet>,
    info: ServerConfig,
}

impl SudactMcp {
    /// Обработчик поверх фасадов сценариев и сбора выборки.
    pub fn new(services: Services, sampler: Sampler, cfg: McpConfig) -> Self {
        Self::with_backend(Arc::new(Facades { services, sampler }), cfg)
    }

    /// Обработчик поверх любого источника ответов (в тестах — подделки).
    pub fn with_backend(backend: Arc<dyn Backend>, cfg: McpConfig) -> Self {
        let text = cfg
            .instructions_override
            .as_deref()
            .unwrap_or_else(|| assets::instructions(cfg.profile));
        let capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_prompts()
            .enable_resources()
            .enable_skills_with_directory_read()
            .build();
        let info = ServerConfig::new(capabilities)
            .with_server_info(
                Implementation::new(SERVER_NAME, env!("CARGO_PKG_VERSION"))
                    .with_title(SERVER_TITLE),
            )
            .with_instructions(limit_instructions(text));
        SudactMcp {
            inner: Arc::new(Inner {
                env: CallEnv {
                    backend,
                    deadline: DIALOGUE_DEADLINE,
                    progress_interval: PROGRESS_INTERVAL,
                    max_chars: MAX_RESPONSE_CHARS,
                },
                tools: ToolSet::for_groups(&cfg.tools),
                info,
            }),
        }
    }

    /// Срок ответа диалогового инструмента (по умолчанию 60 с).
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        Arc::make_mut(&mut self.inner).env.deadline = deadline;
        self
    }

    /// Период уведомлений о ходе выполнения (по умолчанию 10 с).
    pub fn with_progress_interval(mut self, interval: Duration) -> Self {
        Arc::make_mut(&mut self.inner).env.progress_interval = interval;
        self
    }

    /// Потолок размера текста ответа (по умолчанию 40 000 символов).
    pub fn with_max_response_chars(mut self, max: usize) -> Self {
        Arc::make_mut(&mut self.inner).env.max_chars = max;
        self
    }

    /// Включённые инструменты в том виде, в каком их видит клиент.
    pub fn tools(&self) -> &[Tool] {
        self.inner.tools.tools()
    }

    /// Текст `instructions`, который получает клиент.
    pub fn instructions(&self) -> &str {
        self.inner.info.instructions.as_deref().unwrap_or_default()
    }
}

/// Укладывает `instructions` в предел Claude Code; длиннее — предупреждение в
/// журнал (один раз на процесс) и обрезка по границе символа, по возможности —
/// по концу строки.
fn limit_instructions(text: &str) -> String {
    let len = char_len(text);
    if len <= INSTRUCTIONS_MAX_CHARS {
        return text.to_string();
    }
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            chars = len,
            limit = INSTRUCTIONS_MAX_CHARS,
            "instructions длиннее предела и обрезаны"
        );
    }
    let head = match text.char_indices().nth(INSTRUCTIONS_MAX_CHARS) {
        Some((i, _)) => &text[..i],
        None => text,
    };
    match head.rfind('\n') {
        Some(i) if char_len(&head[..i]) >= INSTRUCTIONS_MAX_CHARS * 3 / 4 => {
            head[..i].trim_end().to_string()
        }
        _ => head.to_string(),
    }
}

impl ServerHandler for SudactMcp {
    fn get_info(&self) -> ServerConfig {
        self.inner.info.clone()
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(ProtocolVersion::KNOWN_VERSIONS)
    }

    async fn discover(
        &self,
        _context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, McpError> {
        Ok(DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            self.get_info(),
        )
        .with_ttl_ms(LIST_TTL_MS)
        .with_cache_scope(CacheScope::Public))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(
            ListToolsResult::with_all_items(self.inner.tools.tools().to_vec())
                .with_ttl_ms(LIST_TTL_MS)
                .with_cache_scope(CacheScope::Public),
        )
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.inner.tools.get(name).cloned()
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let Some(kind) = self.inner.tools.resolve(&request.name) else {
            return Err(McpError::invalid_params(
                format!("tool not found: {}", request.name),
                None,
            ));
        };
        let result = call::call_tool(&self.inner.env, kind, request.arguments, &context).await;
        Ok(result.into())
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, McpError> {
        Ok(ListPromptsResult::with_all_items(prompts::list())
            .with_ttl_ms(LIST_TTL_MS)
            .with_cache_scope(CacheScope::Public))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, McpError> {
        prompts::get(&request.name, request.arguments.as_ref()).map(Into::into)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        Ok(ListResourcesResult::with_all_items(skill_set().resources())
            .with_ttl_ms(LIST_TTL_MS)
            .with_cache_scope(CacheScope::Public))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        Ok(ListResourceTemplatesResult::with_all_items(Vec::new())
            .with_ttl_ms(LIST_TTL_MS)
            .with_cache_scope(CacheScope::Public))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        skill_set()
            .read(&request.uri)
            .map(|r| {
                r.with_ttl_ms(LIST_TTL_MS)
                    .with_cache_scope(CacheScope::Public)
                    .into()
            })
            .ok_or_else(|| {
                McpError::resource_not_found(format!("resource not found: {}", request.uri), None)
            })
    }

    async fn list_skills(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListSkillsResult, McpError> {
        let skills = skill_set().skill().cloned().into_iter().collect();
        Ok(ListSkillsResult::with_all_items(skills)
            .with_ttl_ms(LIST_TTL_MS)
            .with_cache_scope(CacheScope::Public))
    }

    async fn get_skill(
        &self,
        request: GetSkillRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetSkillResult, McpError> {
        match skill_set().skill() {
            Some(s) if s.uri == request.uri => Ok(GetSkillResult::new(s.clone())
                .with_ttl_ms(LIST_TTL_MS)
                .with_cache_scope(CacheScope::Public)),
            _ => Err(McpError::invalid_params(
                format!("unknown skill {}", request.uri),
                None,
            )),
        }
    }

    async fn read_resource_directory(
        &self,
        request: ReadResourceDirectoryRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceDirectoryResult, McpError> {
        skill_set()
            .directory(&request.uri)
            .map(|children| {
                ReadResourceDirectoryResult::with_all_items(children)
                    .with_ttl_ms(LIST_TTL_MS)
                    .with_cache_scope(CacheScope::Public)
            })
            .ok_or_else(|| {
                McpError::invalid_params(format!("not a directory: {}", request.uri), None)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_are_limited_on_char_boundary() {
        let short = "коротко";
        assert_eq!(limit_instructions(short), short);
        let long = "ж".repeat(INSTRUCTIONS_MAX_CHARS + 10);
        let cut = limit_instructions(&long);
        assert_eq!(char_len(&cut), INSTRUCTIONS_MAX_CHARS);
        let lines = format!("{}\n{}", "а".repeat(3500), "б".repeat(1000));
        let cut = limit_instructions(&lines);
        assert_eq!(cut, "а".repeat(3500));
    }

    /// Встроенные тексты укладываются в предел сами: обрезка — только страховка
    /// для `--instructions-file`.
    #[test]
    fn builtin_instructions_fit_without_cutting() {
        for p in [Profile::None, Profile::Casuslegal, Profile::Consultant] {
            let text = assets::instructions(p);
            assert!(!text.trim().is_empty(), "{p}");
            assert!(
                char_len(text) <= INSTRUCTIONS_MAX_CHARS,
                "{p}: {} символов",
                char_len(text)
            );
        }
    }

    #[test]
    fn profiles_map() {
        assert_eq!(profile_from_arg(ProfileArg::None), Profile::None);
        assert_eq!(
            profile_from_arg(ProfileArg::Casuslegal),
            Profile::Casuslegal
        );
        assert_eq!(
            profile_from_arg(ProfileArg::Consultant),
            Profile::Consultant
        );
    }
}
