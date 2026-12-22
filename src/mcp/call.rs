//! Вызов инструмента (architecture.md, 8.2, 11).
//!
//! - Аргументы разбираются в типы `api`; ошибка разбора (в том числе лишнее
//!   поле) — результат с `isError` и кодом `invalid_argument`, без обращения к
//!   сценариям.
//! - Сценарий получает токен отмены, дочерний к токену запроса: он срабатывает,
//!   когда клиент отменил вызов, оборвал соединение или истёк срок диалога.
//! - Диалоговый инструмент обязан ответить за `DIALOGUE_DEADLINE`; не успел —
//!   `upstream_timeout` «не успел за 60 с, это не пустой результат».
//! - Если клиент прислал `progressToken`, ему сразу и затем каждые
//!   `PROGRESS_INTERVAL` идут уведомления о ходе выполнения: они не дают
//!   клиенту и прокси оборвать вызов по простою.
//! - Паника в сценарии превращается в ошибку `internal`, а не в обрыв запроса.
//!
//! Ответ: текстовый блок (полное представление, см. [`render`](super::render)),
//! за ним — блоки `resource_link`, если они есть (акт целиком при неполном
//! тексте акта). `structuredContent` — тот же ответ объектом — добавляется
//! только с `--structured-output`: клиент, получив его, отдаёт модели JSON
//! вместо текста, а текст вдвое компактнее (замер 2 декабря 2026 года, Claude
//! Code 2.1.334). Ошибка — текстовый блок с `isError: true`; объект ошибки
//! кладётся в `_meta["sudact/error"]`, а не в `structuredContent`: клиенты на
//! TypeScript SDK сверяют `structuredContent` со схемой `outputSchema` и у
//! результатов с `isError`, и объект ошибки эту проверку не пройдёт — модель
//! вместо нашего сообщения получила бы ошибку клиента.
//!
//! Тот же срок диалога, отмена и уведомления о ходе выполнения действуют при
//! чтении ресурса акта ([`read_act`]).

use std::any::Any;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::FutureExt;
use rmcp::model::{
    CallToolResult, ContentBlock, JsonObject, MetaObject, ProgressNotificationParam,
    ProtocolVersion,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::backend::Backend;
use super::render::{self, Render};
use super::tools::{StatusInput, ToolKind};
use crate::domain::{DocId, ErrorCode, Section, ToolError};

/// Ключ `_meta` результата, под которым лежит объект ошибки.
pub const ERROR_META_KEY: &str = "sudact/error";

/// Что нужно вызову: сценарии и пределы.
#[derive(Clone)]
pub struct CallEnv {
    pub backend: Arc<dyn Backend>,
    pub deadline: Duration,
    pub progress_interval: Duration,
    pub max_chars: usize,
    /// Добавлять `structuredContent` к успешному ответу (`--structured-output`).
    pub structured: bool,
    /// Ссылка для коннектора в локальном HTTP-режиме — в ответ `sudact_status`.
    pub connector_url: Option<String>,
}

/// Выполняет включённый инструмент `kind` и собирает результат.
pub async fn call_tool(
    env: &CallEnv,
    kind: ToolKind,
    args: Option<JsonObject>,
    ctx: &RequestContext<RoleServer>,
) -> CallToolResult {
    let started = Instant::now();
    let result = match kind {
        ToolKind::Search => {
            run(env, kind, args, ctx, |b, i, c| async move {
                b.search(i, c).await
            })
            .await
        }
        ToolKind::GetDecision => {
            run(env, kind, args, ctx, |b, i, c| async move {
                b.get_decision(i, c).await
            })
            .await
        }
        ToolKind::FindCase => {
            run(env, kind, args, ctx, |b, i, c| async move {
                b.find_case(i, c).await
            })
            .await
        }
        ToolKind::FindCourt => {
            run(env, kind, args, ctx, |b, i, c| async move {
                b.find_court(i, c).await
            })
            .await
        }
        ToolKind::ListFilters => {
            run(
                env,
                kind,
                args,
                ctx,
                |b, i, _| async move { b.list_filters(i) },
            )
            .await
        }
        ToolKind::Export => {
            run(env, kind, args, ctx, |b, i, c| async move {
                b.export(i, c).await
            })
            .await
        }
        ToolKind::FindCandidates => {
            run(env, kind, args, ctx, |b, i, c| async move {
                b.find_candidates(i, c).await
            })
            .await
        }
        ToolKind::SampleStart => {
            run(env, kind, args, ctx, |b, i, c| async move {
                b.sample_start(i, c).await
            })
            .await
        }
        ToolKind::SampleStatus => {
            run(env, kind, args, ctx, |b, i, _| async move {
                b.sample_status(i).await
            })
            .await
        }
        ToolKind::SampleRows => {
            run(env, kind, args, ctx, |b, i, _| async move {
                b.sample_rows(i).await
            })
            .await
        }
        ToolKind::Status => {
            let url = env.connector_url.clone();
            run(env, kind, args, ctx, |b, _: StatusInput, _| async move {
                let mut s = b.status().await?;
                if let Some(u) = url {
                    s.notes.push(format!(
                        "локальный HTTP-режим: ссылка для коннектора claude.ai и ChatGPT — {u}. Если в ней адрес 127.0.0.1, укажите адрес своего туннеля в настройке «Публичный адрес туннеля» (SUDACT_PUBLIC_URL)."
                    ));
                }
                Ok(s)
            })
            .await
        }
        ToolKind::Guide => run(env, kind, args, ctx, |b, i, _| async move { b.guide(i) }).await,
    };
    // В журнал — только инструмент, исход и время; параметров запроса нет (architecture.md, 13).
    let outcome = if result.is_error == Some(true) {
        "error"
    } else {
        "ok"
    };
    tracing::info!(
        tool = kind.name(),
        outcome,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "tools/call"
    );
    result
}

async fn run<I, O, F, Fut>(
    env: &CallEnv,
    kind: ToolKind,
    args: Option<JsonObject>,
    ctx: &RequestContext<RoleServer>,
    f: F,
) -> CallToolResult
where
    I: DeserializeOwned,
    O: Render,
    F: FnOnce(Arc<dyn Backend>, I, CancellationToken) -> Fut,
    Fut: Future<Output = Result<O, ToolError>> + Send,
{
    let input: I = match parse_args(kind, args) {
        Ok(i) => i,
        Err(e) => return error_result(kind.name(), &e),
    };
    let cancel = ctx.ct.child_token();
    let work = AssertUnwindSafe(f(env.backend.clone(), input, cancel.clone())).catch_unwind();
    let outcome = if kind.interactive() {
        within_deadline(env, ctx, &cancel, work, kind.name(), || {
            deadline_error(kind, env.deadline)
        })
        .await
    } else {
        settle(kind.name(), work.await)
    };
    match outcome {
        Ok(out) => success_result(
            kind.name(),
            out,
            Shape {
                max_chars: env.max_chars,
                structured: env.structured,
                links: supports_resource_links(ctx),
            },
        ),
        Err(e) => error_result(kind.name(), &e),
    }
}

/// Ждёт работу не дольше срока диалога: отмена клиентом, срок (с отменой
/// токена сценария) и уведомления о ходе выполнения, если клиент прислал
/// `progressToken`.
async fn within_deadline<O>(
    env: &CallEnv,
    ctx: &RequestContext<RoleServer>,
    cancel: &CancellationToken,
    work: impl Future<Output = Result<Result<O, ToolError>, Box<dyn Any + Send>>>,
    what: &str,
    on_deadline: impl FnOnce() -> ToolError,
) -> Result<O, ToolError> {
    let progress = ctx.meta.get_progress_token();
    tokio::select! {
        biased;
        r = work => settle(what, r),
        _ = ctx.ct.cancelled() => Err(ToolError::internal("Вызов отменён клиентом.")),
        _ = tokio::time::sleep(env.deadline) => {
            cancel.cancel();
            Err(on_deadline())
        }
        _ = progress_loop(ctx, progress, env.progress_interval) => {
            Err(ToolError::internal("уведомления о ходе выполнения завершились"))
        }
    }
}

/// Имя акта-ресурса в журнале и сообщениях об ошибках.
const ACT_RESOURCE: &str = "sudact://act";

/// Читает ресурс акта: тот же срок диалога, отмена и ход выполнения, что у
/// диалоговых инструментов. Ошибка сценария становится ошибкой протокола:
/// `not_found` — «ресурса нет», `invalid_argument` — ошибка параметров,
/// остальное — внутренняя ошибка с объектом ошибки в `data`.
pub async fn read_act(
    env: &CallEnv,
    section: Section,
    doc_id: DocId,
    ctx: &RequestContext<RoleServer>,
) -> Result<String, ErrorData> {
    let started = Instant::now();
    let cancel = ctx.ct.child_token();
    let work =
        AssertUnwindSafe(env.backend.act_resource(section, doc_id, cancel.clone())).catch_unwind();
    let outcome = within_deadline(env, ctx, &cancel, work, ACT_RESOURCE, || {
        ToolError::new(
            ErrorCode::UpstreamTimeout,
            format!(
                "Акт не прочитан за {} с, это не значит, что его нет.",
                env.deadline.as_secs_f64().round() as u64
            ),
        )
        .with_action("Повторите чтение ресурса позже.")
    })
    .await;
    // В журнал — только исход и время; какой акт читали, не пишется (architecture.md, 13).
    tracing::info!(
        resource = "act",
        outcome = match &outcome {
            Ok(_) => "ok",
            Err(e) => e.code.as_str(),
        },
        elapsed_ms = started.elapsed().as_millis() as u64,
        "resources/read"
    );
    outcome.map_err(|e| {
        let message = render::render_error(ACT_RESOURCE, &e);
        let data = serde_json::to_value(&e).ok();
        match e.code {
            ErrorCode::NotFound => ErrorData::resource_not_found(message, data),
            ErrorCode::InvalidArgument => ErrorData::invalid_params(message, data),
            _ => ErrorData::internal_error(message, data),
        }
    })
}

/// Разбирает аргументы; без аргументов — пустой объект. Если строгий разбор не
/// прошёл, запись приводится к схеме инструмента ([`fit_to_schema`]) и
/// разбирается ещё раз: клиенты и модели присылают `null` вместо пропуска и
/// `"10"` вместо `10`.
pub fn parse_args<I: DeserializeOwned>(
    kind: ToolKind,
    args: Option<JsonObject>,
) -> Result<I, ToolError> {
    let args = args.unwrap_or_default();
    if let Ok(i) = from_args(&args) {
        return Ok(i);
    }
    from_args(&fit_to_schema(args, &kind.input_schema())).map_err(|(param, e)| {
        let param = param.map(|p| format!("{p}: ")).unwrap_or_default();
        ToolError::invalid(format!("Неверные аргументы {}: {param}{e}.", kind.name())).with_action(
            "Исправьте аргументы по схеме инструмента (inputSchema) и повторите вызов.",
        )
    })
}

/// Строгий разбор; при ошибке — имя параметра, если ошибка в значении.
fn from_args<I: DeserializeOwned>(args: &JsonObject) -> Result<I, (Option<String>, String)> {
    serde_path_to_error::deserialize(Value::Object(args.clone())).map_err(|e| {
        let path = e.path().to_string();
        // Имя лишнего поля уже есть в самом сообщении.
        let named = path != "." && args.contains_key(path.split(['.', '[']).next().unwrap_or(""));
        let e = e.into_inner().to_string();
        let param = (named && !e.starts_with("unknown field")).then_some(path);
        (param, e)
    })
}

/// Приводит запись аргументов к схеме, не меняя смысла: `null` у
/// необязательного параметра — пропуск, строка с числом, `true`/`false` или
/// списком — само значение, целое с нулевой дробью — целое. Число вместо строки
/// (например, номер задания) не приводится: это ошибка вызова. Незнакомые
/// параметры остаются и дают ошибку.
fn fit_to_schema(args: JsonObject, schema: &JsonObject) -> JsonObject {
    let props = schema.get("properties").and_then(Value::as_object);
    let required = |k: &str| {
        schema
            .get("required")
            .and_then(Value::as_array)
            .is_some_and(|r| r.iter().any(|x| x.as_str() == Some(k)))
    };
    args.into_iter()
        .filter_map(|(k, v)| {
            let Some(prop) = props.and_then(|p| p.get(&k)) else {
                return Some((k, v));
            };
            if v.is_null() && !required(&k) {
                return None;
            }
            let v = fit_value(v, prop);
            Some((k, v))
        })
        .collect()
}

fn fit_value(v: Value, prop: &Value) -> Value {
    let ty = prop.get("type").and_then(Value::as_str).unwrap_or_default();
    match (ty, &v) {
        ("integer", Value::String(s)) => s.trim().parse::<i64>().map_or(v, Value::from),
        ("integer", Value::Number(n)) => match n.as_f64() {
            Some(x) if n.is_f64() && x.fract() == 0.0 && x.abs() < 1e15 => Value::from(x as i64),
            _ => v,
        },
        ("boolean", Value::String(s)) => s.trim().parse::<bool>().map_or(v, Value::from),
        ("array", Value::String(s)) => {
            match serde_json::from_str::<Value>(s) {
                Ok(list @ Value::Array(_)) => list,
                // Одно значение вместо списка из одного.
                _ if prop.pointer("/items/type").and_then(Value::as_str) == Some("string")
                    && !s.trim().is_empty() =>
                {
                    Value::Array(vec![v])
                }
                _ => v,
            }
        }
        _ => v,
    }
}

/// Ошибка истечения срока диалога.
pub fn deadline_error(kind: ToolKind, deadline: Duration) -> ToolError {
    ToolError::new(
        ErrorCode::UpstreamTimeout,
        format!(
            "{} не успел за {} с, это не пустой результат.",
            kind.name(),
            deadline.as_secs_f64().round() as u64
        ),
    )
    .with_action(
        "Повторите вызов позже или сузьте запрос: меньше разделов, формулировок или limit.",
    )
}

/// Итог сценария; паника — ошибка `internal` с записью в журнал.
fn settle<O>(
    what: &str,
    r: Result<Result<O, ToolError>, Box<dyn Any + Send>>,
) -> Result<O, ToolError> {
    match r {
        Ok(r) => r,
        Err(panic) => {
            let msg = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            tracing::error!(tool = what, panic = %msg, "паника в сценарии инструмента");
            Err(
                ToolError::internal(format!("Внутренняя ошибка сервера при выполнении {what}."))
                    .with_action("Сообщите владельцу сервера; повтор вряд ли поможет."),
            )
        }
    }
}

/// Уведомления о ходе выполнения: сразу и затем каждые `interval`.
/// Без `progressToken` — ничего, будущее не завершается.
async fn progress_loop(
    ctx: &RequestContext<RoleServer>,
    token: Option<rmcp::model::ProgressToken>,
    interval: Duration,
) {
    let Some(token) = token else {
        return std::future::pending().await;
    };
    let mut step: u32 = 0;
    loop {
        let message = if step == 0 {
            "запрос принят".to_string()
        } else {
            format!(
                "ожидание ответа sudact: {} с",
                (interval * step).as_secs_f64().round() as u64
            )
        };
        let note =
            ProgressNotificationParam::new(token.clone(), f64::from(step)).with_message(message);
        if let Err(e) = ctx.peer.notify_progress(note).await {
            tracing::debug!(error = %e, "уведомление о ходе выполнения не отправлено");
        }
        tokio::time::sleep(interval).await;
        step = step.saturating_add(1);
    }
}

/// Клиент понимает блоки `resource_link`: они появились в ревизии
/// `2025-06-18`, и клиент прежней ревизии мог бы отвергнуть весь ответ.
/// Ревизия неизвестна — блоков нет: текст ответа и без них говорит, как
/// получить остальное.
pub fn supports_resource_links(ctx: &RequestContext<RoleServer>) -> bool {
    ctx.protocol_version()
        .is_some_and(|v| v >= ProtocolVersion::V_2025_06_18)
}

/// Форма успешного ответа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    /// Потолок размера текста.
    pub max_chars: usize,
    /// Добавлять `structuredContent` (`--structured-output`).
    pub structured: bool,
    /// Добавлять блоки `resource_link` ([`supports_resource_links`]).
    pub links: bool,
}

/// Успешный результат: текст, за ним блоки `resource_link` (если клиент их
/// понимает); с `structured` — ещё `structuredContent` из той же усечённой
/// структуры.
pub fn success_result<O: Render>(tool: &str, mut out: O, shape: Shape) -> CallToolResult {
    let text = out.fit(shape.max_chars);
    let mut content = vec![ContentBlock::text(text)];
    if shape.links {
        content.extend(
            out.resource_links()
                .into_iter()
                .map(ContentBlock::resource_link),
        );
    }
    let mut r = CallToolResult::success(content);
    if shape.structured {
        match serde_json::to_value(&out) {
            Ok(v) => r.structured_content = Some(v),
            Err(e) => {
                return error_result(
                    tool,
                    &ToolError::internal(format!("Ответ не удалось сериализовать: {e}.")),
                );
            }
        }
    }
    r
}

/// Результат-ошибка: компактный текст и объект ошибки в `_meta`.
pub fn error_result(tool: &str, e: &ToolError) -> CallToolResult {
    let mut r = CallToolResult::error(vec![ContentBlock::text(render::render_error(tool, e))]);
    if let Ok(v) = serde_json::to_value(e) {
        let mut meta = JsonObject::new();
        meta.insert(ERROR_META_KEY.into(), v);
        r.meta = Some(MetaObject::from(meta));
    }
    r
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::api::{DecisionInput, FindCandidatesInput, SampleRowsInput, SearchInput};

    fn parse<I: DeserializeOwned>(kind: ToolKind, v: Value) -> Result<I, ToolError> {
        let Value::Object(o) = v else {
            panic!("не объект")
        };
        parse_args(kind, Some(o))
    }

    #[test]
    fn loose_values_are_fitted_to_the_schema() {
        let i: SearchInput = parse(
            ToolKind::Search,
            json!({"query": "неустойка", "limit": "15", "area": null, "scope": null}),
        )
        .unwrap();
        assert_eq!((i.limit, i.area, i.scope), (Some(15), None, None));
        let i: SearchInput = parse(ToolKind::Search, json!({"query": "q", "limit": 10.0})).unwrap();
        assert_eq!(i.limit, Some(10));
        let i: DecisionInput = parse(
            ToolKind::GetDecision,
            json!({"url_or_id": "T13cdsfA411P", "whole_word": null, "offset": " 30000 "}),
        )
        .unwrap();
        assert!(!i.whole_word);
        assert_eq!(i.offset, Some(30000));
        let i: DecisionInput = parse(
            ToolKind::GetDecision,
            json!({"url_or_id": "T13cdsfA411P", "find": "иск", "whole_word": "true"}),
        )
        .unwrap();
        assert!(i.whole_word);
        for queries in [json!("[\"а\", \"б\"]"), json!(["а", "б"])] {
            let i: FindCandidatesInput =
                parse(ToolKind::FindCandidates, json!({"queries": queries})).unwrap();
            assert_eq!(i.queries, vec!["а", "б"]);
        }
        let i: FindCandidatesInput =
            parse(ToolKind::FindCandidates, json!({"queries": "неустойка"})).unwrap();
        assert_eq!(i.queries, vec!["неустойка"]);
    }

    #[test]
    fn wrong_values_stay_errors_and_name_the_parameter() {
        let e = parse::<SearchInput>(ToolKind::Search, json!({"limit": "десять"})).unwrap_err();
        assert!(
            e.message.contains("sudact_search: limit: "),
            "{}",
            e.message
        );
        let e = parse::<SampleRowsInput>(ToolKind::SampleRows, json!({"job_id": 5})).unwrap_err();
        assert!(e.message.contains("job_id: "), "{}", e.message);
        // Обязательный параметр со значением null — ошибка, а не пропуск.
        let e =
            parse::<DecisionInput>(ToolKind::GetDecision, json!({"url_or_id": null})).unwrap_err();
        assert!(e.message.contains("url_or_id"), "{}", e.message);
        // Незнакомый параметр не выбрасывается и при null.
        let e =
            parse::<SearchInput>(ToolKind::Search, json!({"query": "q", "max": null})).unwrap_err();
        assert!(e.message.contains("unknown field `max`"), "{}", e.message);
        assert!(!e.message.contains("max: unknown"), "{}", e.message);
    }
}
