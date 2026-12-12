//! Протокол MCP в одном процессе: клиент `rmcp` ↔ [`SudactMcp`] поверх подделки
//! источника, через `initialize` (прежняя эпоха) и `server/discover` (2026-07-28).
//! Сеть, хранилище и заглушки `services`/`sampling` не задействуются.

mod mcp_common;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mcp_common::{Fake, server, structured};
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResult, ClientConfig, ErrorCode as RpcCode,
    GetPromptRequestParams, GetSkillRequestParams, JsonObject, ProgressNotificationParam,
    ProtocolVersion, ReadResourceDirectoryRequestParams, ReadResourceRequestParams,
    ResourceContents, SkillResources,
};
use rmcp::service::{NotificationContext, RunningService, ServiceError};
use rmcp::{
    ClientHandler, ClientLifecycleMode, ClientServiceExt, RoleClient, ServerHandler, ServiceExt,
};
use serde_json::{Value, json};
use sudact_mcp::assets;
use sudact_mcp::config::ToolGroup;
use sudact_mcp::mcp::{LIST_TTL_MS, McpConfig, SudactMcp};

/// Клиент, который запоминает уведомления о ходе выполнения.
#[derive(Clone, Default)]
struct Client {
    legacy: bool,
    /// Ревизия для `initialize` вместо 2025-11-25.
    version: Option<ProtocolVersion>,
    progress: Arc<Mutex<Vec<ProgressNotificationParam>>>,
}

impl ClientHandler for Client {
    fn get_info(&self) -> ClientConfig {
        if let Some(v) = &self.version {
            ClientConfig::default().with_protocol_version(v.clone())
        } else if self.legacy {
            ClientConfig::default().with_protocol_version(ProtocolVersion::V_2025_11_25)
        } else {
            ClientConfig::default()
        }
    }

    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        if let Ok(mut p) = self.progress.lock() {
            p.push(params);
        }
    }
}

type Running = RunningService<RoleClient, Client>;

fn spawn_server(s: SudactMcp) -> tokio::io::DuplexStream {
    let (server_side, client_side) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        if let Ok(running) = s.serve(server_side).await {
            let _ = running.waiting().await;
        }
    });
    client_side
}

/// Прежняя эпоха: `initialize` с версией 2025-11-25.
async fn legacy(s: SudactMcp) -> (Running, Client) {
    let client = Client {
        legacy: true,
        ..Default::default()
    };
    let running = client
        .clone()
        .serve(spawn_server(s))
        .await
        .expect("initialize");
    (running, client)
}

/// Ревизия 2026-07-28: `server/discover` и метаданные в каждом запросе.
async fn modern(s: SudactMcp) -> (Running, Client) {
    let client = Client::default();
    let running = client
        .clone()
        .serve_with_lifecycle(
            spawn_server(s),
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .expect("discover");
    (running, client)
}

fn args(v: Value) -> JsonObject {
    match v {
        Value::Object(o) => o,
        _ => panic!("ожидался объект"),
    }
}

fn call(name: &'static str, a: Value) -> CallToolRequestParams {
    CallToolRequestParams::new(name).with_arguments(args(a))
}

fn text_of(r: &CallToolResult) -> String {
    assert_eq!(r.content.len(), 1, "ровно один текстовый блок");
    r.content[0].as_text().expect("текст").text.clone()
}

fn error_code(e: ServiceError) -> RpcCode {
    match e {
        ServiceError::McpError(e) => e.code,
        other => panic!("ожидалась ошибка MCP, получено {other:?}"),
    }
}

#[tokio::test]
async fn initialize_reports_identity_capabilities_and_instructions() {
    for (c, _) in [
        legacy(server(Fake::new(), McpConfig::default())).await,
        modern(server(Fake::new(), McpConfig::default())).await,
    ] {
        let info = c.peer_info().expect("сведения о сервере");
        let si = info.server_info.as_ref().expect("serverInfo");
        assert_eq!(si.name, "sudact-mcp-rs");
        assert_eq!(si.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(
            si.title.as_deref(),
            Some("sudact — практика нижестоящих судов РФ")
        );
        let instr = info.instructions.as_deref().expect("instructions");
        assert!(!instr.is_empty());
        assert!(instr.chars().count() <= 4096);
        assert_eq!(instr, assets::instructions(assets::Profile::None));
        let caps = &info.capabilities;
        assert!(caps.tools.is_some());
        assert!(caps.prompts.is_some());
        assert!(caps.resources.is_some());
        assert!(caps.supports_skills());
        assert!(caps.supports_directory_read());
        assert!(!caps.supports_tasks(), "задачи MCP — этап 5");
        c.cancel().await.expect("cancel");
    }
}

#[tokio::test]
async fn protocol_versions_of_both_eras() {
    let (c, _) = legacy(server(Fake::new(), McpConfig::default())).await;
    assert_eq!(
        c.peer_info().unwrap().protocol_version,
        ProtocolVersion::V_2025_11_25
    );
    c.cancel().await.unwrap();
    let (c, _) = modern(server(Fake::new(), McpConfig::default())).await;
    assert_eq!(
        c.peer_info().unwrap().protocol_version,
        ProtocolVersion::V_2026_07_28
    );
    c.cancel().await.unwrap();
    let s = server(Fake::new(), McpConfig::default());
    assert_eq!(
        s.supported_protocol_versions().as_ref(),
        ProtocolVersion::KNOWN_VERSIONS
    );
}

#[tokio::test]
async fn instructions_profile_and_override() {
    let cfg = McpConfig {
        profile: assets::Profile::Casuslegal,
        ..Default::default()
    };
    let s = server(Fake::new(), cfg);
    assert_eq!(
        s.instructions(),
        assets::instructions(assets::Profile::Casuslegal)
    );
    let cfg = McpConfig {
        instructions_override: Some("Свой текст.\n".repeat(600)),
        ..Default::default()
    };
    let s = server(Fake::new(), cfg);
    assert!(s.instructions().chars().count() <= 4096);
    assert!(s.instructions().starts_with("Свой текст."));
}

#[tokio::test]
async fn tools_list_with_cache_hints_titles_annotations_schemas() {
    let (c, _) = modern(server(Fake::new(), McpConfig::default())).await;
    let page = c.list_tools(None).await.expect("tools/list");
    assert_eq!(page.ttl_ms, Some(LIST_TTL_MS));
    assert_eq!(page.ttl_ms, Some(86_400_000));
    assert_eq!(page.cache_scope, Some(CacheScope::Public));
    let names: Vec<&str> = page.tools.iter().map(|t| t.name.as_ref()).collect();
    assert_eq!(names, assets::TOOL_NAMES);
    for t in &page.tools {
        assert!(t.name.len() <= 64);
        let title = t.title.as_deref().expect("title");
        assert!(!title.is_empty() && title.chars().count() <= 40, "{title}");
        assert_eq!(t.description.as_deref(), assets::tool_description(&t.name));
        assert_eq!(t.input_schema["type"], "object", "{}", t.name);
        // Схема входа ужата: без $defs и описаний полей.
        let input = serde_json::to_string(&*t.input_schema).unwrap();
        assert!(
            !input.contains("$defs") && !input.contains("\"description\""),
            "{}: {input}",
            t.name
        );
        // По умолчанию схем выхода нет (structuredContent выключен).
        assert!(t.output_schema.is_none(), "{}", t.name);
        let a = t.annotations.as_ref().expect("annotations");
        assert_eq!(a.title.as_deref(), Some(title));
        let open = matches!(
            t.name.as_ref(),
            "sudact_search"
                | "sudact_get_decision"
                | "sudact_find_case"
                | "sudact_find_court"
                | "sudact_export"
                | "sudact_find_candidates"
                | "sudact_sample_start"
                | "sudact_status"
        );
        assert_eq!(a.open_world_hint, Some(open), "{}", t.name);
        if t.name == "sudact_sample_start" || t.name == "sudact_export" {
            assert_eq!(a.read_only_hint, Some(false), "{}", t.name);
            assert_eq!(a.idempotent_hint, Some(true));
            assert_eq!(a.destructive_hint, Some(false));
        } else {
            assert_eq!(a.read_only_hint, Some(true), "{}", t.name);
        }
    }
    let get = page
        .tools
        .iter()
        .find(|t| t.name == "sudact_get_decision")
        .unwrap();
    assert_eq!(
        get.input_schema["properties"]["whole_word"]["type"],
        "boolean"
    );
    assert_eq!(get.input_schema["required"], json!(["url_or_id"]));
    // Лишние поля запрещены схемой.
    let search = &page.tools[0];
    assert_eq!(search.input_schema["additionalProperties"], false);
    c.cancel().await.unwrap();

    // Прежняя эпоха: SDK убирает подсказки кэширования, список тот же.
    let (c, _) = legacy(server(Fake::new(), McpConfig::default())).await;
    let page = c.list_tools(None).await.expect("tools/list");
    assert_eq!(page.tools.len(), 12);
    assert_eq!(page.ttl_ms, None);
    assert!(page.tools.iter().all(|t| t.output_schema.is_none()));
    c.cancel().await.unwrap();

    // С --structured-output — схемы выхода у всех инструментов, вход тот же.
    for (c, _) in [
        modern(server(Fake::new(), structured())).await,
        legacy(server(Fake::new(), structured())).await,
    ] {
        let page = c.list_tools(None).await.expect("tools/list");
        assert_eq!(page.tools.len(), 12);
        for t in &page.tools {
            let out = t.output_schema.as_ref().expect("outputSchema");
            assert_eq!(out["type"], "object", "{}", t.name);
            let plain = server(Fake::new(), McpConfig::default());
            let same = plain.tools().iter().find(|p| p.name == t.name).unwrap();
            assert_eq!(same.input_schema, t.input_schema);
        }
        c.cancel().await.unwrap();
    }
}

#[tokio::test]
async fn only_enabled_groups_are_listed_and_callable() {
    let cfg = McpConfig {
        tools: vec![ToolGroup::Core],
        ..Default::default()
    };
    let s = server(Fake::new(), cfg);
    assert!(s.get_tool("sudact_search").is_some());
    assert!(s.get_tool("sudact_sample_start").is_none());
    assert!(s.get_tool("no_such_tool").is_none());
    let (c, _) = modern(s).await;
    let page = c.list_tools(None).await.unwrap();
    let names: Vec<&str> = page.tools.iter().map(|t| t.name.as_ref()).collect();
    assert_eq!(
        names,
        [
            "sudact_search",
            "sudact_get_decision",
            "sudact_find_case",
            "sudact_find_court",
            "sudact_list_filters",
            "sudact_export"
        ]
    );
    // Выключенный инструмент неотличим от несуществующего: -32602.
    let e = c
        .call_tool(call("sudact_sample_status", json!({"job_id": "x"})))
        .await
        .expect_err("выключен");
    assert_eq!(error_code(e), RpcCode::INVALID_PARAMS);
    let e = c
        .call_tool(call("search_court_practice", json!({})))
        .await
        .expect_err("нет такого");
    assert_eq!(error_code(e), RpcCode::INVALID_PARAMS);
    c.cancel().await.unwrap();
}

#[tokio::test]
async fn bad_arguments_are_tool_errors_without_reaching_the_backend() {
    let fake = Fake::new();
    let (c, _) = modern(server(fake.clone(), McpConfig::default())).await;
    let r = c
        .call_tool(call(
            "sudact_search",
            json!({"query": "неустойка", "max_per_section": 20}),
        ))
        .await
        .expect("результат с isError");
    assert_eq!(r.is_error, Some(true));
    assert!(r.structured_content.is_none());
    let text = text_of(&r);
    assert!(text.contains("ошибка invalid_argument"), "{text}");
    assert!(text.contains("unknown field `max_per_section`"), "{text}");
    let meta = r.meta.as_ref().expect("_meta");
    assert_eq!(meta["sudact/error"]["code"], "invalid_argument");
    assert_eq!(fake.search_calls.load(Ordering::SeqCst), 0);

    // Неверный тип и отсутствующее обязательное поле.
    for (tool, a) in [
        ("sudact_search", json!({"limit": "десять"})),
        ("sudact_get_decision", json!({})),
        ("sudact_list_filters", json!({"section": "moon"})),
        ("sudact_status", json!({"verbose": true})),
        ("sudact_sample_rows", json!({"job_id": 5})),
    ] {
        let r = c.call_tool(call(tool, a)).await.expect("результат");
        assert_eq!(r.is_error, Some(true), "{tool}");
        assert!(text_of(&r).contains("invalid_argument"), "{tool}");
    }
    c.cancel().await.unwrap();
}

/// По умолчанию ответ — один текстовый блок без `structuredContent`: клиент
/// отдаёт модели наш текст, а не JSON.
#[tokio::test]
async fn success_is_one_text_block_without_structured_content() {
    let fake = Fake::new();
    for (c, _) in [
        legacy(server(fake.clone(), McpConfig::default())).await,
        modern(server(fake.clone(), McpConfig::default())).await,
    ] {
        let r = c
            .call_tool(call("sudact_search", json!({"query": "неустойка"})))
            .await
            .expect("результат");
        assert_eq!(r.is_error, Some(false));
        let text = text_of(&r);
        assert!(text.contains("## Суды общей юрисдикции (regular): найдено 3 320; показано 3"));
        assert!(!text.trim_start().starts_with('{'), "текст — не JSON");
        assert!(r.structured_content.is_none());

        // Инструменты без аргументов и локальные.
        let r = c
            .call_tool(CallToolRequestParams::new("sudact_status"))
            .await
            .unwrap();
        assert_eq!(r.is_error, Some(false));
        assert!(text_of(&r).contains("Схема поиска: ajax"));
        assert!(r.structured_content.is_none());
        let r = c
            .call_tool(call("sudact_list_filters", json!({"section": "regular"})))
            .await
            .unwrap();
        assert!(text_of(&r).contains("Город Москва [77]"));
        let r = c
            .call_tool(call("sudact_sample_rows", json!({"job_id": "j"})))
            .await
            .unwrap();
        assert!(text_of(&r).contains("Задание j: строки 0–1 из 2"));
        assert!(r.structured_content.is_none());
        let r = c
            .call_tool(CallToolRequestParams::new("sudact_guide"))
            .await
            .unwrap();
        assert!(text_of(&r).contains("overview — Обзор"));
        // Ошибка: объект ошибки — в _meta, как и со structuredContent.
        let r = c
            .call_tool(call("sudact_sample_status", json!({"job_id": "j9"})))
            .await
            .unwrap();
        assert_eq!(r.is_error, Some(true));
        assert!(r.structured_content.is_none());
        assert_eq!(
            r.meta.as_ref().unwrap()["sudact/error"]["code"],
            "job_not_found"
        );
        c.cancel().await.unwrap();
    }
    assert_eq!(fake.search_calls.load(Ordering::SeqCst), 2);
}

/// `sudact_export`: ответ — перечень файлов текстом, без `structuredContent`;
/// ошибка задания — `isError` с кодом; лишнее поле — `invalid_argument`.
#[tokio::test]
async fn export_tool_lists_files() {
    let (c, _) = modern(server(Fake::new(), McpConfig::default())).await;
    let r = c
        .call_tool(call(
            "sudact_export",
            json!({"items": ["AbCd0000xyZ"], "name": "link"}),
        ))
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(false));
    assert!(r.structured_content.is_none());
    assert_eq!(r.content.len(), 1, "только текст");
    let text = text_of(&r);
    assert!(
        text.starts_with("Выгрузка sudact-20261202-a1b2c3: 2 акта по ссылке"),
        "{text}"
    );
    assert!(text.contains("1. acts/regular_AbCd0000xyZ.md — "), "{text}");
    let r = c
        .call_tool(call("sudact_export", json!({"job_id": "missing"})))
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(true));
    assert_eq!(
        r.meta.as_ref().unwrap()["sudact/error"]["code"],
        "job_not_found"
    );
    let r = c
        .call_tool(call(
            "sudact_export",
            json!({"items": ["x"], "view": "full"}),
        ))
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(true));
    assert!(text_of(&r).contains("ошибка invalid_argument"));
    c.cancel().await.unwrap();
}

/// С `--structured-output` — прежнее поведение: текст и `structuredContent`
/// из одной усечённой структуры.
#[tokio::test]
async fn structured_output_adds_structured_content() {
    let fake = Fake::new();
    let (c, _) = legacy(server(fake.clone(), structured())).await;
    let r = c
        .call_tool(call("sudact_search", json!({"query": "неустойка"})))
        .await
        .expect("результат");
    assert_eq!(r.is_error, Some(false));
    let text = text_of(&r);
    assert!(text.contains("## Суды общей юрисдикции (regular): найдено 3 320; показано 3"));
    let sc = r.structured_content.as_ref().expect("structuredContent");
    assert_eq!(sc["source"], "sudact");
    assert_eq!(sc["sections"].as_array().unwrap().len(), 2);
    assert_eq!(sc["truncated"], false);

    let r = c
        .call_tool(call("sudact_sample_rows", json!({"job_id": "j"})))
        .await
        .unwrap();
    assert_eq!(
        r.structured_content.as_ref().unwrap()["rows"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // Ошибка — без structuredContent: объект ошибки в _meta.
    let r = c
        .call_tool(call("sudact_sample_status", json!({"job_id": "j9"})))
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(true));
    assert!(r.structured_content.is_none());
    assert!(r.meta.as_ref().unwrap()["sudact/error"].is_object());
    c.cancel().await.unwrap();
}

/// Ответ `sudact_get_decision`, в котором не весь текст акта, несёт после
/// текста один блок `resource_link` на акт целиком — и без structuredContent,
/// и с ним.
#[tokio::test]
async fn partial_decision_links_the_whole_act() {
    for cfg in [McpConfig::default(), structured()] {
        let with_sc = cfg.structured_output;
        let (c, _) = modern(server(Fake::new(), cfg)).await;
        // По умолчанию — шапка и резолютив длинного акта.
        let r = c
            .call_tool(call(
                "sudact_get_decision",
                json!({"url_or_id": "AbCd0005xyZ"}),
            ))
            .await
            .unwrap();
        assert_eq!(r.is_error, Some(false));
        assert_eq!(r.content.len(), 2, "текст и ссылка");
        let text = r.content[0].as_text().expect("сначала текст").text.clone();
        assert!(text.contains("шапка и резолютивная часть"), "{text}");
        let link = r.content[1].as_resource_link().expect("resource_link");
        assert_eq!(link.uri, "sudact://act/regular/AbCd0005xyZ");
        assert_eq!(link.name, "Полный текст акта AbCd0005xyZ");
        assert_eq!(link.mime_type.as_deref(), Some("text/markdown"));
        assert!(link.description.is_some());
        assert_eq!(r.structured_content.is_some(), with_sc);
        if with_sc {
            assert_eq!(r.structured_content.as_ref().unwrap()["view"], "operative");
        }
        // Весь текст — без ссылки.
        let r = c
            .call_tool(call(
                "sudact_get_decision",
                json!({"url_or_id": "AbCd0005xyZ", "view": "full"}),
            ))
            .await
            .unwrap();
        assert_eq!(r.content.len(), 1);
        assert!(text_of(&r).contains("Текст акта."));
        // В выдаче поиска ссылок на акты нет.
        let r = c
            .call_tool(call("sudact_search", json!({"query": "неустойка"})))
            .await
            .unwrap();
        assert_eq!(r.content.len(), 1);
        c.cancel().await.unwrap();
    }

    // Ревизия до 2025-06-18 блоков resource_link не знает: только текст.
    for (version, links) in [
        (ProtocolVersion::V_2025_03_26, 0),
        (ProtocolVersion::V_2025_06_18, 1),
        (ProtocolVersion::V_2025_11_25, 1),
    ] {
        let client = Client {
            version: Some(version.clone()),
            ..Default::default()
        };
        let c = client
            .serve(spawn_server(server(Fake::new(), McpConfig::default())))
            .await
            .expect("initialize");
        assert_eq!(c.peer_info().unwrap().protocol_version, version);
        let r = c
            .call_tool(call(
                "sudact_get_decision",
                json!({"url_or_id": "AbCd0005xyZ"}),
            ))
            .await
            .unwrap();
        assert_eq!(r.content.len(), 1 + links, "{version}");
        assert!(r.content[0].as_text().is_some());
        c.cancel().await.unwrap();
    }
}

#[tokio::test]
async fn backend_errors_and_panics_are_tool_errors() {
    let fake = Arc::new(Fake {
        search_fails: true,
        ..Default::default()
    });
    let (c, _) = modern(server(fake, McpConfig::default())).await;
    let r = c
        .call_tool(call("sudact_search", json!({"query": "x"})))
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(true));
    let text = text_of(&r);
    assert!(
        text.starts_with("sudact_search: ошибка upstream_blocked"),
        "{text}"
    );
    assert!(text.contains("Повторить не раньше чем через 900 с"));
    assert_eq!(
        r.meta.as_ref().unwrap()["sudact/error"]["retry_after_secs"],
        900
    );

    let r = c
        .call_tool(call("sudact_sample_status", json!({"job_id": "j9"})))
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(true));
    assert!(text_of(&r).contains("ошибка job_not_found"));

    // Паника в сценарии — ошибка internal, сервер продолжает работать.
    let r = c
        .call_tool(call("sudact_find_court", json!({"name": "Никулинский"})))
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(true));
    assert!(text_of(&r).contains("ошибка internal"));
    let r = c
        .call_tool(call(
            "sudact_get_decision",
            json!({"url_or_id": "AbCd0005xyZ"}),
        ))
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(false));
    c.cancel().await.unwrap();
}

#[tokio::test]
async fn dialogue_deadline_gives_upstream_timeout_and_cancels() {
    let fake = Arc::new(Fake {
        search_delay: Duration::from_secs(30),
        ..Default::default()
    });
    let s = server(fake.clone(), McpConfig::default()).with_deadline(Duration::from_secs(1));
    let (c, _) = modern(s).await;
    let started = std::time::Instant::now();
    let r = c
        .call_tool(call("sudact_search", json!({"query": "x"})))
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(r.is_error, Some(true));
    let text = text_of(&r);
    assert!(text.contains("ошибка upstream_timeout"), "{text}");
    assert!(
        text.contains("не успел за 1 с, это не пустой результат"),
        "{text}"
    );
    // Токен отмены, переданный сценарию, сработал.
    for _ in 0..50 {
        if fake.search_cancelled.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(fake.search_cancelled.load(Ordering::SeqCst));
    c.cancel().await.unwrap();
}

#[tokio::test]
async fn progress_notifications_while_waiting() {
    let fake = Arc::new(Fake {
        search_delay: Duration::from_millis(450),
        ..Default::default()
    });
    let s = server(fake, McpConfig::default()).with_progress_interval(Duration::from_millis(100));
    let (c, client) = legacy(s).await;
    let r = c
        .call_tool(call("sudact_search", json!({"query": "x"})))
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(false));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let progress = client.progress.lock().unwrap().clone();
    assert!(progress.len() >= 3, "уведомлений: {}", progress.len());
    assert_eq!(progress[0].message.as_deref(), Some("запрос принят"));
    assert!(progress.windows(2).all(|w| w[1].progress > w[0].progress));

    // Локальные инструменты уведомлений не шлют.
    client.progress.lock().unwrap().clear();
    c.call_tool(call("sudact_sample_rows", json!({"job_id": "j"})))
        .await
        .unwrap();
    assert!(client.progress.lock().unwrap().is_empty());
    c.cancel().await.unwrap();
}

#[tokio::test]
async fn prompts_list_and_get() {
    let (c, _) = modern(server(Fake::new(), McpConfig::default())).await;
    let page = c.list_prompts(None).await.expect("prompts/list");
    assert_eq!(page.ttl_ms, Some(LIST_TTL_MS));
    let names: Vec<&str> = page.prompts.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["stats", "rare"]);
    let mut a = JsonObject::new();
    a.insert("question".into(), "как часто снижают неустойку".into());
    let p = c
        .get_prompt(GetPromptRequestParams::new("stats").with_arguments(a))
        .await
        .expect("prompts/get");
    let body = serde_json::to_string(&p.messages).unwrap();
    assert!(body.contains("как часто снижают неустойку"));
    assert!(!body.contains("{{question}}"));
    let e = c
        .get_prompt(GetPromptRequestParams::new("nope"))
        .await
        .expect_err("нет такого промпта");
    assert_eq!(error_code(e), RpcCode::INVALID_PARAMS);
    c.cancel().await.unwrap();
}

#[tokio::test]
async fn skills_roundtrip_with_digests() {
    for (c, _) in [
        modern(server(Fake::new(), McpConfig::default())).await,
        legacy(server(Fake::new(), McpConfig::default())).await,
    ] {
        let page = c.list_skills(None).await.expect("skills/list");
        assert_eq!(page.skills.len(), 1);
        let skill = &page.skills[0];
        skill.validate().expect("запись скилла корректна");
        assert_eq!(skill.uri, "skill://sudact-stats/SKILL.md");
        assert_eq!(skill.name(), assets::SKILL_NAME);

        let got = c
            .get_skill(GetSkillRequestParams::new(skill.uri.clone()))
            .await
            .expect("skills/get");
        assert_eq!(&got.skill, skill);
        let e = c
            .get_skill(GetSkillRequestParams::new("skill://other/SKILL.md"))
            .await
            .expect_err("нет такого скилла");
        assert_eq!(error_code(e), RpcCode::INVALID_PARAMS);

        let SkillResources::Files(files) = &skill.resources else {
            panic!("ожидался перечень файлов");
        };
        let listed = c.list_all_resources().await.expect("resources/list");
        assert_eq!(listed.len(), files.len());
        assert_eq!(listed.len(), assets::skill_files().len());
        for f in files {
            assert!(listed.iter().any(|r| r.uri == f.uri));
            let r = c
                .read_resource(ReadResourceRequestParams::new(f.uri.clone()))
                .await
                .expect("resources/read");
            let ResourceContents::TextResourceContents {
                text, mime_type, ..
            } = &r.contents[0]
            else {
                panic!("ожидался текст");
            };
            f.verify(text.as_bytes())
                .expect("sha256 и размер совпадают");
            if f.uri.ends_with(".md") {
                assert_eq!(mime_type.as_deref(), Some("text/markdown"));
            }
        }
        let root = c
            .read_resource_directory(ReadResourceDirectoryRequestParams::new(
                "skill://sudact-stats",
            ))
            .await
            .expect("resources/directory/read");
        assert!(root.resources.iter().any(|r| r.uri == skill.uri));
        c.cancel().await.unwrap();
    }
}

#[tokio::test]
async fn unknown_resource_is_not_found() {
    let (c, _) = legacy(server(Fake::new(), McpConfig::default())).await;
    let e = c
        .read_resource(ReadResourceRequestParams::new(
            "skill://sudact-stats/nope.md",
        ))
        .await
        .expect_err("нет такого ресурса");
    assert_eq!(error_code(e), RpcCode::RESOURCE_NOT_FOUND);
    c.cancel().await.unwrap();
    // В 2026-07-28 тот же отказ идёт стандартным кодом -32602 (делает SDK).
    let (c, _) = modern(server(Fake::new(), McpConfig::default())).await;
    let e = c
        .read_resource(ReadResourceRequestParams::new("file:///etc/passwd"))
        .await
        .expect_err("нет такого ресурса");
    assert_eq!(error_code(e), RpcCode::INVALID_PARAMS);
    c.cancel().await.unwrap();
}

fn read(uri: &str) -> ReadResourceRequestParams {
    ReadResourceRequestParams::new(uri)
}

fn mcp_error(e: ServiceError) -> rmcp::ErrorData {
    match e {
        ServiceError::McpError(e) => e,
        other => panic!("ожидалась ошибка MCP, получено {other:?}"),
    }
}

/// Акт как ресурс: шаблон в `resources/templates/list`, чтение в Markdown;
/// `resources/list` акты не перечисляет.
#[tokio::test]
async fn act_resource_template_and_read() {
    let fake = Fake::new();
    for (c, _) in [
        legacy(server(fake.clone(), McpConfig::default())).await,
        modern(server(fake.clone(), McpConfig::default())).await,
    ] {
        let templates = c
            .list_all_resource_templates()
            .await
            .expect("resources/templates/list");
        assert_eq!(templates.len(), 1);
        let t = &templates[0];
        assert_eq!(t.uri_template, "sudact://act/{section}/{doc_id}");
        assert_eq!(t.mime_type.as_deref(), Some("text/markdown"));
        assert!(
            t.description
                .as_deref()
                .is_some_and(|d| d.contains("doc_id"))
        );
        let listed = c.list_all_resources().await.expect("resources/list");
        assert!(!listed.is_empty());
        assert!(listed.iter().all(|r| r.uri.starts_with("skill://")));

        let uri = "sudact://act/arbitral/AbCd0005xyZ";
        let r = c.read_resource(read(uri)).await.expect("resources/read");
        assert_eq!(r.contents.len(), 1);
        let ResourceContents::TextResourceContents {
            uri: got,
            mime_type,
            text,
            ..
        } = &r.contents[0]
        else {
            panic!("ожидался текст");
        };
        assert_eq!(got, uri);
        assert_eq!(mime_type.as_deref(), Some("text/markdown"));
        assert!(text.starts_with("---\n"), "{text}");
        assert!(text.contains("doc_id: \"AbCd0005xyZ\"\nsection: arbitral\n"));
        c.cancel().await.unwrap();
    }
    assert_eq!(fake.act_calls.load(Ordering::SeqCst), 2);
}

/// Ресурс акта законодательства: `doc_id` — путь с косыми как есть или с
/// `%2F` (так шаблон раскрывает клиент); косая в конце не мешает. Прежние
/// ссылки `/law/doc/ID/` и прописные буквы — ошибка параметров.
#[tokio::test]
async fn law_act_resource_accepts_slashes() {
    let fake = Fake::new();
    let (c, _) = legacy(server(fake.clone(), McpConfig::default())).await;
    let path = "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/statia-330";
    for uri in [
        format!("sudact://act/law/{path}"),
        format!("sudact://act/law/{}", path.replace('/', "%2F")),
        format!("sudact://act/law/{path}/"),
    ] {
        let r = c.read_resource(read(&uri)).await.expect(&uri);
        let ResourceContents::TextResourceContents { text, .. } = &r.contents[0] else {
            panic!("ожидался текст");
        };
        assert!(
            text.contains(&format!("doc_id: \"{path}\"\nsection: law\n")),
            "{uri}: {text}"
        );
    }
    assert_eq!(fake.act_calls.load(Ordering::SeqCst), 3);
    for uri in [
        "sudact://act/law/doc/Jqlk9EXMNfm1",
        "sudact://act/law/GK-RF",
        "sudact://act/law/gk-rf-chast1//statia-1",
    ] {
        let e = c.read_resource(read(uri)).await.expect_err(uri);
        assert_eq!(error_code(e), RpcCode::INVALID_PARAMS, "{uri}");
    }
    let e = c
        .read_resource(read("sudact://act/law/"))
        .await
        .expect_err("пустой путь");
    assert_eq!(error_code(e), RpcCode::RESOURCE_NOT_FOUND);
    assert_eq!(fake.act_calls.load(Ordering::SeqCst), 3);
    c.cancel().await.unwrap();
}

/// Ошибки чтения акта — ошибки протокола: нет акта или чужой адрес —
/// «ресурса нет», неверный `doc_id` — ошибка параметров, сбой источника —
/// внутренняя ошибка с кодом, действием и объектом ошибки в `data`.
#[tokio::test]
async fn act_resource_errors() {
    let fake = Fake::new();
    let (c, _) = legacy(server(fake.clone(), McpConfig::default())).await;
    let e = mcp_error(
        c.read_resource(read("sudact://act/regular/Missing0001"))
            .await
            .expect_err("нет акта"),
    );
    assert_eq!(e.code, RpcCode::RESOURCE_NOT_FOUND);
    assert!(e.message.contains("ошибка not_found"), "{}", e.message);
    for uri in [
        "sudact://act/moon/AbCd0005xyZ",
        "sudact://act/regular/AbCd0005xyZ/extra",
        "sudact://act/regular",
        "sudact://judge/regular/AbCd0005xyZ",
    ] {
        let e = c.read_resource(read(uri)).await.expect_err(uri);
        assert_eq!(error_code(e), RpcCode::RESOURCE_NOT_FOUND, "{uri}");
    }
    for uri in [
        "sudact://act/regular/abc",
        "sudact://act/vsrf/AbCd0005xyZ%2F..",
    ] {
        let e = c.read_resource(read(uri)).await.expect_err(uri);
        assert_eq!(error_code(e), RpcCode::INVALID_PARAMS, "{uri}");
    }
    let e = mcp_error(
        c.read_resource(read("sudact://act/regular/Blocked0001"))
            .await
            .expect_err("сбой источника"),
    );
    assert_eq!(e.code, RpcCode::INTERNAL_ERROR);
    assert!(
        e.message.contains("ошибка upstream_blocked"),
        "{}",
        e.message
    );
    assert!(e.message.contains("Повторить не раньше чем через 900 с"));
    assert_eq!(e.data.as_ref().unwrap()["retry_after_secs"], 900);
    // Чужие и неверные адреса до сценария не доходят.
    assert_eq!(fake.act_calls.load(Ordering::SeqCst), 2);
    c.cancel().await.unwrap();

    // В 2026-07-28 «ресурса нет» идёт кодом -32602 (делает SDK).
    let (c, _) = modern(server(fake.clone(), McpConfig::default())).await;
    let e = c
        .read_resource(read("sudact://act/regular/Missing0001"))
        .await
        .expect_err("нет акта");
    assert_eq!(error_code(e), RpcCode::INVALID_PARAMS);
    c.cancel().await.unwrap();
}

/// Чтение акта подчиняется сроку диалога: не успел — ошибка
/// `upstream_timeout`, сценарий получает отмену.
#[tokio::test]
async fn act_resource_obeys_dialogue_deadline() {
    let fake = Fake::new();
    let s = server(fake.clone(), McpConfig::default()).with_deadline(Duration::from_secs(1));
    let (c, _) = legacy(s).await;
    let started = std::time::Instant::now();
    let e = mcp_error(
        c.read_resource(read("sudact://act/regular/Slow000001"))
            .await
            .expect_err("срок истёк"),
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(e.code, RpcCode::INTERNAL_ERROR);
    assert!(
        e.message.contains("ошибка upstream_timeout"),
        "{}",
        e.message
    );
    for _ in 0..50 {
        if fake.act_cancelled.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(fake.act_cancelled.load(Ordering::SeqCst));
    c.cancel().await.unwrap();
}

/// Имена инструментов, упомянутые в тексте (поля вроде `sudact_title` не в счёт).
fn tool_mentions(text: &str) -> Vec<&'static str> {
    assets::TOOL_NAMES
        .iter()
        .copied()
        .filter(|name| {
            text.match_indices(name).any(|(i, _)| {
                let next = text[i + name.len()..].chars().next();
                !next.is_some_and(|c| c.is_alphanumeric() || c == '_')
            })
        })
        .collect()
}

/// Выключенные группы инструментов (`--tools`) не должны направлять модель к
/// выключенным инструментам: промпты и скилл режима статистики скрыты без
/// группы stats, а `instructions` прямо называют выключенные инструменты.
#[tokio::test]
async fn disabled_groups_do_not_steer_to_disabled_tools() {
    let all = [ToolGroup::Core, ToolGroup::Stats, ToolGroup::Service];
    for mask in 0u8..8 {
        let groups: Vec<ToolGroup> = all
            .iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, g)| *g)
            .collect();
        let cfg = McpConfig {
            tools: groups.clone(),
            ..Default::default()
        };
        let s = server(Fake::new(), cfg);
        let enabled: Vec<String> = s.tools().iter().map(|t| t.name.to_string()).collect();
        let disabled: Vec<&str> = assets::TOOL_NAMES
            .iter()
            .copied()
            .filter(|n| !enabled.iter().any(|e| e == n))
            .collect();
        let instructions = s.instructions().to_string();
        assert!(instructions.chars().count() <= 4096, "{groups:?}");
        // Строка о выключенных инструментах — только когда что-то выключено.
        let declared = instructions
            .lines()
            .find(|l| l.starts_with("Выключены на этом сервере:"))
            .unwrap_or_default()
            .to_string();
        assert_eq!(declared.is_empty(), disabled.is_empty(), "{groups:?}");
        for n in &disabled {
            assert!(tool_mentions(&declared).contains(n), "{groups:?}: {n}");
        }

        let (c, _) = modern(s).await;
        let stats = groups.contains(&ToolGroup::Stats);
        let mut texts: Vec<(String, String)> = Vec::new();
        for t in c.list_tools(None).await.unwrap().tools {
            texts.push((
                format!("описание {}", t.name),
                t.description.unwrap_or_default().to_string(),
            ));
        }
        let prompts = c.list_prompts(None).await.unwrap().prompts;
        assert_eq!(prompts.len(), if stats { 2 } else { 0 }, "{groups:?}");
        for p in &prompts {
            let got = c
                .get_prompt(GetPromptRequestParams::new(p.name.clone()))
                .await
                .unwrap();
            texts.push((
                format!("промпт {}", p.name),
                serde_json::to_string(&got.messages).unwrap(),
            ));
        }
        if !stats {
            let e = c
                .get_prompt(GetPromptRequestParams::new("stats"))
                .await
                .expect_err("промпт скрыт");
            assert_eq!(error_code(e), RpcCode::INVALID_PARAMS);
        }
        let skills = c.list_skills(None).await.unwrap().skills;
        assert_eq!(skills.len(), usize::from(stats), "{groups:?}");
        let resources = c.list_all_resources().await.unwrap();
        assert_eq!(resources.is_empty(), !stats, "{groups:?}");
        for r in &resources {
            let got = c
                .read_resource(ReadResourceRequestParams::new(r.uri.clone()))
                .await
                .unwrap();
            if let ResourceContents::TextResourceContents { text, .. } = &got.contents[0] {
                texts.push((format!("ресурс {}", r.uri), text.clone()));
            }
        }
        if !stats {
            let uri = "skill://sudact-stats/SKILL.md";
            assert!(c.get_skill(GetSkillRequestParams::new(uri)).await.is_err());
            assert!(
                c.read_resource(ReadResourceRequestParams::new(uri))
                    .await
                    .is_err()
            );
            assert!(
                c.read_resource_directory(ReadResourceDirectoryRequestParams::new(
                    "skill://sudact-stats"
                ))
                .await
                .is_err()
            );
        }
        // Ресурсы актов — вместе с группой core.
        let core = groups.contains(&ToolGroup::Core);
        let templates = c.list_all_resource_templates().await.unwrap();
        assert_eq!(templates.len(), usize::from(core), "{groups:?}");
        for t in &templates {
            texts.push((
                format!("шаблон {}", t.uri_template),
                t.description.clone().unwrap_or_default(),
            ));
        }
        let act = c
            .read_resource(ReadResourceRequestParams::new(
                "sudact://act/regular/AbCd0005xyZ",
            ))
            .await;
        assert_eq!(act.is_ok(), core, "{groups:?}");
        texts.push(("instructions".into(), instructions.clone()));
        for (what, text) in &texts {
            for n in tool_mentions(text) {
                assert!(
                    enabled.iter().any(|e| e == n) || tool_mentions(&declared).contains(&n),
                    "{groups:?}: {what} направляет к выключенному {n}"
                );
            }
        }
        c.cancel().await.unwrap();
    }
}
