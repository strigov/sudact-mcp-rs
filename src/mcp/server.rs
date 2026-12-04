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
//! (`tools/list`, `prompts/list`, `resources/list`, `resources/templates/list`,
//! `skills/*`, `resources/read` файлов скилла, `server/discover`) отдаются с
//! `ttlMs` = 24 ч и `cacheScope: public`; для клиентов прежней эпохи SDK сам
//! убирает эти поля.
//!
//! Ресурсы: файлы скилла `skill://…` (с группой stats) и акты
//! `sudact://act/{section}/{doc_id}` (с группой core, см. [`acts`](super::acts)).
//! `resources/list` акты не перечисляет — только шаблон в
//! `resources/templates/list`; чтение акта подчиняется сроку диалога.
//!
//! Вызов выключенного или неизвестного инструмента — ошибка протокола `-32602`
//! «tool not found», как у маршрутизатора инструментов SDK и по спецификации MCP;
//! выключенный инструмент неотличим от несуществующего.
//!
//! Выключенные группы (`--tools`) не должны направлять модель к выключенным
//! инструментам: без группы stats не публикуются промпты `stats` и `rare` и
//! скилл `sudact-stats` (они построены на её инструментах), а в конец
//! `instructions` добавляется строка с именами выключенных инструментов —
//! она же снимает ссылки на них в остальных текстах.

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
    ReadResourceResult, ResourceContents, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};

use super::backend::{Backend, Facades};
use super::call::{self, CallEnv};
use super::render::char_len;
use super::skills::{SkillSet, skill_set};
use super::tools::ToolSet;
use super::{
    ACT_TTL_MS, DIALOGUE_DEADLINE, INSTRUCTIONS_MAX_CHARS, LIST_TTL_MS, MAX_RESPONSE_CHARS,
    PROGRESS_INTERVAL, SERVER_NAME, SERVER_TITLE, acts, prompts,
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
    /// Публиковать `outputSchema` и отвечать со `structuredContent`
    /// (`--structured-output`). По умолчанию выключено: клиент, получив
    /// `structuredContent`, отдаёт модели JSON вместо компактного текста.
    pub structured_output: bool,
    /// Ссылка для коннектора в локальном HTTP-режиме (`--local-http`):
    /// `sudact_status` показывает её, чтобы пользователь вставил её в claude.ai
    /// или ChatGPT (architecture.md, 12.5).
    pub connector_url: Option<String>,
}

impl Default for McpConfig {
    fn default() -> Self {
        McpConfig {
            profile: Profile::None,
            tools: vec![ToolGroup::Core, ToolGroup::Stats, ToolGroup::Service],
            instructions_override: None,
            structured_output: false,
            connector_url: None,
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
        let tools = ToolSet::for_groups(&cfg.tools, cfg.structured_output);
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
            .with_instructions(compose_instructions(text, &tools.disabled_names()));
        SudactMcp {
            inner: Arc::new(Inner {
                env: CallEnv {
                    backend,
                    deadline: DIALOGUE_DEADLINE,
                    progress_interval: PROGRESS_INTERVAL,
                    max_chars: MAX_RESPONSE_CHARS,
                    structured: cfg.structured_output,
                    connector_url: cfg.connector_url.clone(),
                },
                tools,
                info,
            }),
        }
    }

    /// Промпты и скилл режима статистики опубликованы: они построены на
    /// инструментах группы stats.
    fn stats_published(&self) -> bool {
        self.inner.tools.group_enabled(ToolGroup::Stats)
    }

    /// Скилл сервера, если он опубликован.
    fn skills(&self) -> Option<&'static SkillSet> {
        self.stats_published().then(skill_set)
    }

    /// Ресурсы актов `sudact://act/…` доступны: они продолжают инструменты
    /// группы core.
    fn acts_published(&self) -> bool {
        self.inner.tools.group_enabled(ToolGroup::Core)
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

/// Текст `instructions`: основной текст и, если часть инструментов выключена,
/// строка с их именами в конце. Под эту строку в пределе Claude Code
/// оставляется место, так что обрезается только основной текст.
fn compose_instructions(text: &str, disabled: &[&str]) -> String {
    if disabled.is_empty() {
        return limit_instructions(text, INSTRUCTIONS_MAX_CHARS);
    }
    let line = format!(
        "Выключены на этом сервере: {}. Их нет в списке инструментов: не вызывайте их и пропускайте шаги, которые на них ссылаются.",
        disabled.join(", ")
    );
    let room = INSTRUCTIONS_MAX_CHARS.saturating_sub(char_len(&line) + 2);
    let head = limit_instructions(text, room);
    let head = head.trim_end();
    if head.is_empty() {
        line
    } else {
        format!("{head}\n\n{line}")
    }
}

/// Укладывает `instructions` в `max` символов (предел Claude Code); длиннее —
/// предупреждение в журнал (один раз на процесс) и обрезка по границе символа,
/// по возможности — по концу строки.
fn limit_instructions(text: &str, max: usize) -> String {
    let len = char_len(text);
    if len <= max {
        return text.to_string();
    }
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            chars = len,
            limit = max,
            "instructions длиннее предела и обрезаны"
        );
    }
    let head = match text.char_indices().nth(max) {
        Some((i, _)) => &text[..i],
        None => text,
    };
    match head.rfind('\n') {
        Some(i) if char_len(&head[..i]) >= max * 3 / 4 => head[..i].trim_end().to_string(),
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
        let items = if self.stats_published() {
            prompts::list()
        } else {
            Vec::new()
        };
        Ok(ListPromptsResult::with_all_items(items)
            .with_ttl_ms(LIST_TTL_MS)
            .with_cache_scope(CacheScope::Public))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, McpError> {
        if !self.stats_published() {
            return Err(prompts::unknown(&request.name));
        }
        prompts::get(&request.name, request.arguments.as_ref()).map(Into::into)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let items = self.skills().map(SkillSet::resources).unwrap_or_default();
        Ok(ListResourcesResult::with_all_items(items)
            .with_ttl_ms(LIST_TTL_MS)
            .with_cache_scope(CacheScope::Public))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        let items = if self.acts_published() {
            vec![acts::template()]
        } else {
            Vec::new()
        };
        Ok(ListResourceTemplatesResult::with_all_items(items)
            .with_ttl_ms(LIST_TTL_MS)
            .with_cache_scope(CacheScope::Public))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let not_found =
            || McpError::resource_not_found(format!("resource not found: {}", request.uri), None);
        if let Some(parsed) = acts::parse_act_uri(&request.uri) {
            if !self.acts_published() {
                return Err(not_found());
            }
            let (section, doc_id) = parsed?;
            let text = call::read_act(&self.inner.env, section, doc_id, &context).await?;
            return Ok(ReadResourceResult::new(vec![
                ResourceContents::text(text, request.uri.clone()).with_mime_type(acts::ACT_MIME),
            ])
            .with_ttl_ms(ACT_TTL_MS)
            .with_cache_scope(CacheScope::Public)
            .into());
        }
        self.skills()
            .and_then(|s| s.read(&request.uri))
            .map(|r| {
                r.with_ttl_ms(LIST_TTL_MS)
                    .with_cache_scope(CacheScope::Public)
                    .into()
            })
            .ok_or_else(not_found)
    }

    async fn list_skills(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListSkillsResult, McpError> {
        let skills = self
            .skills()
            .and_then(SkillSet::skill)
            .cloned()
            .into_iter()
            .collect();
        Ok(ListSkillsResult::with_all_items(skills)
            .with_ttl_ms(LIST_TTL_MS)
            .with_cache_scope(CacheScope::Public))
    }

    async fn get_skill(
        &self,
        request: GetSkillRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetSkillResult, McpError> {
        match self.skills().and_then(SkillSet::skill) {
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
        self.skills()
            .and_then(|s| s.directory(&request.uri))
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
        let max = INSTRUCTIONS_MAX_CHARS;
        let short = "коротко";
        assert_eq!(limit_instructions(short, max), short);
        let long = "ж".repeat(max + 10);
        let cut = limit_instructions(&long, max);
        assert_eq!(char_len(&cut), max);
        let lines = format!("{}\n{}", "а".repeat(3500), "б".repeat(1000));
        let cut = limit_instructions(&lines, max);
        assert_eq!(cut, "а".repeat(3500));
    }

    /// Строка о выключенных инструментах всегда целиком помещается в предел:
    /// обрезается основной текст, а не она.
    #[test]
    fn disabled_line_survives_the_limit() {
        assert_eq!(compose_instructions("текст", &[]), "текст");
        let s = compose_instructions("текст\n", &["sudact_guide", "sudact_status"]);
        assert_eq!(
            s,
            "текст\n\nВыключены на этом сервере: sudact_guide, sudact_status. Их нет в списке инструментов: не вызывайте их и пропускайте шаги, которые на них ссылаются."
        );
        let long = "Свой текст.\n".repeat(600);
        let s = compose_instructions(&long, &["sudact_guide"]);
        assert!(char_len(&s) <= INSTRUCTIONS_MAX_CHARS);
        assert!(s.starts_with("Свой текст."));
        assert!(
            s.lines()
                .last()
                .unwrap()
                .starts_with("Выключены на этом сервере: sudact_guide.")
        );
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
