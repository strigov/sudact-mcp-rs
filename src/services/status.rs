//! `sudact_status` и `sudact_guide`: без обращений к сайту (architecture.md, 10, 13).

use serde_json::Value;

use super::Inner;
use super::common::shown;
use crate::api::{CanaryRecord, GuideInput, GuideOutput, GuideTopicInfo, StatusOutput};
use crate::assets;
use crate::domain::{PARSER_VERSION, ToolError};

/// Ключ `meta`, под которым команда `doctor --record` хранит итог канарейки.
pub(crate) const CANARY_META_KEY: &str = "canary";

/// Значение перечисления так, как оно уходит в JSON.
fn wire<T: serde::Serialize>(v: &T) -> String {
    match serde_json::to_value(v) {
        Ok(Value::String(s)) => s,
        Ok(other) => other.to_string(),
        Err(_) => "unknown".to_string(),
    }
}

pub(super) async fn status(inner: &Inner) -> Result<StatusOutput, ToolError> {
    let mut notes: Vec<String> = Vec::new();
    let (search_path, upstream) = match &inner.source {
        Some(src) => {
            let st = src.client().status();
            (
                wire(&st.search_path),
                serde_json::to_value(&st).unwrap_or(Value::Null),
            )
        }
        None => ("unknown".to_string(), Value::Null),
    };
    let store = match inner.store.stats().await {
        Ok(s) => serde_json::to_value(&s).unwrap_or(Value::Null),
        Err(e) => {
            tracing::warn!(error = %e, "состояние хранилища не прочитано");
            notes.push("состояние хранилища не прочитано; подробности — в журнале сервера.".into());
            Value::Null
        }
    };
    let canary = match inner.store.get_meta(CANARY_META_KEY).await {
        Ok(Some(raw)) => match serde_json::from_str::<CanaryRecord>(&raw) {
            Ok(c) => Some(c),
            Err(_) => {
                notes.push(
                    "запись последней канарейки повреждена; запустите doctor --record.".into(),
                );
                None
            }
        },
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(error = %e, "запись канарейки не прочитана");
            notes.push("запись последней канарейки не прочитана.".into());
            None
        }
    };
    let jobs = match &inner.jobs_summary {
        Some(f) => f().await,
        None => None,
    };
    Ok(StatusOutput {
        version: env!("CARGO_PKG_VERSION").to_string(),
        parser_version: PARSER_VERSION,
        dicts_built_at: inner.dicts.built_at.clone(),
        profile: inner.cfg.profile.as_str().to_string(),
        tools: inner.cfg.tools.clone(),
        search_path,
        upstream,
        store,
        canary,
        jobs,
        notes,
    })
}

pub(super) fn guide(input: GuideInput) -> Result<GuideOutput, ToolError> {
    let topics: Vec<GuideTopicInfo> = assets::guide_topics()
        .iter()
        .map(|t| GuideTopicInfo {
            id: t.id.to_string(),
            title: t.title.to_string(),
        })
        .collect();
    let Some(topic) = input
        .topic
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return Ok(GuideOutput {
            topic: None,
            title: None,
            content: None,
            topics,
        });
    };
    let key = topic.to_ascii_lowercase().replace('_', "-");
    match assets::guide_topics().iter().find(|t| t.id == key) {
        Some(t) => Ok(GuideOutput {
            topic: Some(t.id.to_string()),
            title: Some(t.title.to_string()),
            content: Some(t.content.to_string()),
            topics,
        }),
        None => Err(
            ToolError::invalid(format!("topic: неизвестная тема «{}».", shown(topic)))
                .with_action("Выберите тему из списка или вызовите sudact_guide без topic.")
                .with_suggestions(topics.into_iter().map(|t| t.id).collect()),
        ),
    }
}
