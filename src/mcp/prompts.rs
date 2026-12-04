//! Промпты MCP (architecture.md, 10): запуск режима статистики (`stats`) и
//! поиска редких решений (`rare`). В Claude Code видны как `/сервер:stats`.
//! Оба ведут к инструментам группы stats и без неё не публикуются (`server`).
//!
//! Тексты — в `assets::prompts()`; единственный аргумент `question`
//! необязателен и подставляется вместо `{{question}}` (без аргумента — пустая строка).

use rmcp::ErrorData as McpError;
use rmcp::model::{GetPromptResult, JsonObject, Prompt, PromptArgument, PromptMessage, Role};
use serde_json::Value;

use crate::assets;

/// Имя аргумента промптов.
pub const QUESTION: &str = "question";

const PLACEHOLDER: &str = "{{question}}";

/// Промпты для `prompts/list`.
pub fn list() -> Vec<Prompt> {
    assets::prompts()
        .iter()
        .map(|p| {
            Prompt::new(
                p.name,
                Some(p.description),
                Some(vec![
                    PromptArgument::new(QUESTION)
                        .with_description("Вопрос пользователя (необязательно)")
                        .with_required(false),
                ]),
            )
        })
        .collect()
}

/// Ошибка `prompts/get` для неизвестного (или скрытого) промпта: `-32602`.
pub fn unknown(name: &str) -> McpError {
    McpError::invalid_params(format!("unknown prompt: {name}"), None)
}

/// Промпт для `prompts/get`. Неизвестное имя — `-32602`.
pub fn get(name: &str, arguments: Option<&JsonObject>) -> Result<GetPromptResult, McpError> {
    let Some(p) = assets::prompts().iter().find(|p| p.name == name) else {
        return Err(unknown(name));
    };
    let question = arguments
        .and_then(|a| a.get(QUESTION))
        .map(|v| match v {
            Value::String(s) => s.trim().to_string(),
            Value::Null => String::new(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    let text = p.text.replace(PLACEHOLDER, &question);
    Ok(
        GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
            .with_description(p.description),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_stats_and_rare() {
        let names: Vec<String> = list().into_iter().map(|p| p.name).collect();
        assert!(names.contains(&"stats".to_string()));
        assert!(names.contains(&"rare".to_string()));
        for p in list() {
            let args = p.arguments.expect("аргументы");
            assert_eq!(args.len(), 1);
            assert_eq!(args[0].name, QUESTION);
            assert_eq!(args[0].required, Some(false));
        }
    }

    #[test]
    fn substitutes_question() {
        let mut a = JsonObject::new();
        a.insert(QUESTION.into(), "  как часто снижают неустойку  ".into());
        let r = get("stats", Some(&a)).unwrap();
        let text = serde_json::to_string(&r.messages[0]).unwrap();
        assert!(text.contains("как часто снижают неустойку"));
        assert!(!text.contains(PLACEHOLDER));
        let r = get("rare", None).unwrap();
        let text = serde_json::to_string(&r.messages[0]).unwrap();
        assert!(!text.contains(PLACEHOLDER));
        assert!(get("nope", None).is_err());
    }
}
