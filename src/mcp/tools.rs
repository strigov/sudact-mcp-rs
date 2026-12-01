//! Перечень инструментов (architecture.md, 8.1): имена, группы, заголовки,
//! аннотации, схемы входа и выхода.
//!
//! Описания берутся из `assets::tool_description`, схемы — из типов `api`
//! теми же функциями `rmcp`, что и у макросов SDK (JSON Schema 2020-12, корень —
//! объект, `$defs` внутри схемы). Список строится один раз на каждый набор
//! включённых групп и дальше только клонируется.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use rmcp::handler::server::tool::{schema_for_input, schema_for_output};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::api::*;
use crate::assets;
use crate::config::ToolGroup;

/// Параметры `sudact_status`: аргументов нет, лишние отклоняются.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StatusInput {}

/// Инструмент сервера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ToolKind {
    Search,
    GetDecision,
    FindCase,
    FindCourt,
    ListFilters,
    FindCandidates,
    SampleStart,
    SampleStatus,
    SampleRows,
    Status,
    Guide,
}

impl ToolKind {
    /// Все инструменты в порядке architecture.md, 8.1.
    pub const ALL: [ToolKind; 11] = [
        ToolKind::Search,
        ToolKind::GetDecision,
        ToolKind::FindCase,
        ToolKind::FindCourt,
        ToolKind::ListFilters,
        ToolKind::FindCandidates,
        ToolKind::SampleStart,
        ToolKind::SampleStatus,
        ToolKind::SampleRows,
        ToolKind::Status,
        ToolKind::Guide,
    ];

    /// Имя инструмента в протоколе.
    pub fn name(self) -> &'static str {
        match self {
            ToolKind::Search => "sudact_search",
            ToolKind::GetDecision => "sudact_get_decision",
            ToolKind::FindCase => "sudact_find_case",
            ToolKind::FindCourt => "sudact_find_court",
            ToolKind::ListFilters => "sudact_list_filters",
            ToolKind::FindCandidates => "sudact_find_candidates",
            ToolKind::SampleStart => "sudact_sample_start",
            ToolKind::SampleStatus => "sudact_sample_status",
            ToolKind::SampleRows => "sudact_sample_rows",
            ToolKind::Status => "sudact_status",
            ToolKind::Guide => "sudact_guide",
        }
    }

    pub fn from_name(name: &str) -> Option<ToolKind> {
        ToolKind::ALL.into_iter().find(|k| k.name() == name)
    }

    /// Группа, которая включает инструмент (`--tools`).
    pub fn group(self) -> ToolGroup {
        match self {
            ToolKind::Search
            | ToolKind::GetDecision
            | ToolKind::FindCase
            | ToolKind::FindCourt
            | ToolKind::ListFilters => ToolGroup::Core,
            ToolKind::FindCandidates
            | ToolKind::SampleStart
            | ToolKind::SampleStatus
            | ToolKind::SampleRows => ToolGroup::Stats,
            ToolKind::Status | ToolKind::Guide => ToolGroup::Service,
        }
    }

    /// Короткий заголовок для интерфейса клиента.
    pub fn title(self) -> &'static str {
        match self {
            ToolKind::Search => "Поиск актов нижестоящих судов",
            ToolKind::GetDecision => "Текст акта",
            ToolKind::FindCase => "Акты по номеру дела",
            ToolKind::FindCourt => "Название суда для фильтра",
            ToolKind::ListFilters => "Значения фильтров раздела",
            ToolKind::FindCandidates => "Кандидаты в редкие решения",
            ToolKind::SampleStart => "Запуск сбора выборки",
            ToolKind::SampleStatus => "Состояние сбора выборки",
            ToolKind::SampleRows => "Строки выборки",
            ToolKind::Status => "Состояние сервера и источника",
            ToolKind::Guide => "Методика работы с sudact",
        }
    }

    /// Инструмент ничего не меняет. Исключение — запуск сбора выборки:
    /// он создаёт задание (повторный запуск возвращает то же задание).
    pub fn read_only(self) -> bool {
        !matches!(self, ToolKind::SampleStart)
    }

    /// Инструмент обращается к sudact (открытый мир).
    pub fn open_world(self) -> bool {
        matches!(
            self,
            ToolKind::Search
                | ToolKind::GetDecision
                | ToolKind::FindCase
                | ToolKind::FindCourt
                | ToolKind::FindCandidates
                | ToolKind::SampleStart
                | ToolKind::Status
        )
    }

    /// Диалоговый инструмент: обязан ответить за `DIALOGUE_DEADLINE`, клиенту
    /// шлются уведомления о ходе выполнения. Это все инструменты, которые
    /// ждут sudact; `sample_status` и `sample_rows` читают только хранилище.
    pub fn interactive(self) -> bool {
        self.open_world()
    }

    pub fn annotations(self) -> ToolAnnotations {
        let a = ToolAnnotations::with_title(self.title())
            .read_only(self.read_only())
            .open_world(self.open_world());
        if self.read_only() {
            a
        } else {
            a.destructive(false).idempotent(true)
        }
    }

    /// Описание из `assets`; первая фраза — граница применения.
    pub fn description(self) -> &'static str {
        assets::tool_description(self.name()).unwrap_or("Инструмент sudact.")
    }

    fn schemas(self) -> (Arc<JsonObject>, Arc<JsonObject>) {
        fn pair<I, O>() -> (Arc<JsonObject>, Arc<JsonObject>)
        where
            I: JsonSchema + 'static,
            O: JsonSchema + 'static,
        {
            (input::<I>(), compact_output(schema_for_output::<O>()))
        }
        match self {
            ToolKind::Search => pair::<SearchInput, SearchOutput>(),
            ToolKind::GetDecision => pair::<DecisionInput, DecisionOutput>(),
            ToolKind::FindCase => pair::<FindCaseInput, FindCaseOutput>(),
            ToolKind::FindCourt => pair::<FindCourtInput, FindCourtOutput>(),
            ToolKind::ListFilters => pair::<ListFiltersInput, ListFiltersOutput>(),
            ToolKind::FindCandidates => pair::<FindCandidatesInput, FindCandidatesOutput>(),
            ToolKind::SampleStart => pair::<SampleStartInput, SampleStartOutput>(),
            ToolKind::SampleStatus => pair::<SampleStatusInput, SampleStatusOutput>(),
            ToolKind::SampleRows => pair::<SampleRowsInput, SampleRowsOutput>(),
            ToolKind::Status => pair::<StatusInput, StatusOutput>(),
            ToolKind::Guide => pair::<GuideInput, GuideOutput>(),
        }
    }

    /// Определение инструмента для `tools/list`.
    pub fn definition(self) -> Tool {
        let (input, output) = self.schemas();
        Tool::new(self.name(), self.description(), input)
            .with_title(self.title())
            .with_raw_output_schema(output)
            .with_annotations(self.annotations())
    }
}

/// Схема входа. Корень обязан быть объектом; иначе — ошибка в журнал и
/// пустая схема объекта (такого быть не должно: проверяется тестами).
fn input<T: JsonSchema + 'static>() -> Arc<JsonObject> {
    schema_for_input::<T>().unwrap_or_else(|e| {
        tracing::error!(error = %e, schema = std::any::type_name::<T>(), "схема входа не объект");
        let mut o = JsonObject::new();
        o.insert("type".into(), "object".into());
        Arc::new(o)
    })
}

/// Схема выхода без описаний и заголовков полей: структура сохраняется, а
/// `tools/list` не раздувается (описания полей видны модели в тексте ответа).
/// Ключ `description` внутри `properties` — имя поля, а не описание: его не трогаем.
fn compact_output(schema: Arc<JsonObject>) -> Arc<JsonObject> {
    fn strip(v: &mut serde_json::Value, in_properties: bool) {
        match v {
            serde_json::Value::Object(map) => {
                if !in_properties {
                    map.remove("description");
                    map.remove("title");
                }
                for (k, child) in map.iter_mut() {
                    strip(
                        child,
                        !in_properties && (k == "properties" || k == "$defs" || k == "definitions"),
                    );
                }
            }
            serde_json::Value::Array(items) => {
                for child in items {
                    strip(child, false);
                }
            }
            _ => {}
        }
    }
    let mut v = serde_json::Value::Object((*schema).clone());
    strip(&mut v, false);
    match v {
        serde_json::Value::Object(map) => Arc::new(map),
        _ => schema,
    }
}

/// Набор включённых групп в виде битовой маски.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct GroupSet(u8);

impl GroupSet {
    fn bit(g: ToolGroup) -> u8 {
        match g {
            ToolGroup::Core => 1,
            ToolGroup::Stats => 2,
            ToolGroup::Service => 4,
        }
    }

    pub fn from_groups(groups: &[ToolGroup]) -> GroupSet {
        GroupSet(groups.iter().fold(0, |m, g| m | Self::bit(*g)))
    }

    pub fn contains(self, g: ToolGroup) -> bool {
        self.0 & Self::bit(g) != 0
    }
}

/// Включённые инструменты с готовыми определениями.
#[derive(Debug)]
pub struct ToolSet {
    groups: GroupSet,
    tools: Vec<Tool>,
}

impl ToolSet {
    fn build(groups: GroupSet) -> ToolSet {
        let tools = ToolKind::ALL
            .into_iter()
            .filter(|k| groups.contains(k.group()))
            .map(ToolKind::definition)
            .collect();
        ToolSet { groups, tools }
    }

    /// Набор для групп; строится один раз на процесс и затем разделяется.
    pub fn for_groups(groups: &[ToolGroup]) -> Arc<ToolSet> {
        static CACHE: OnceLock<Mutex<HashMap<GroupSet, Arc<ToolSet>>>> = OnceLock::new();
        let key = GroupSet::from_groups(groups);
        let mut cache = CACHE
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache
            .entry(key)
            .or_insert_with(|| Arc::new(ToolSet::build(key)))
            .clone()
    }

    pub fn enabled(&self, kind: ToolKind) -> bool {
        self.groups.contains(kind.group())
    }

    /// Группа включена (`--tools`).
    pub fn group_enabled(&self, group: ToolGroup) -> bool {
        self.groups.contains(group)
    }

    /// Имена выключенных инструментов в порядке architecture.md, 8.1.
    pub fn disabled_names(&self) -> Vec<&'static str> {
        ToolKind::ALL
            .into_iter()
            .filter(|k| !self.enabled(*k))
            .map(ToolKind::name)
            .collect()
    }

    /// Включённый инструмент по имени.
    pub fn resolve(&self, name: &str) -> Option<ToolKind> {
        ToolKind::from_name(name).filter(|k| self.enabled(*k))
    }

    pub fn tools(&self) -> &[Tool] {
        &self.tools
    }

    pub fn get(&self, name: &str) -> Option<&Tool> {
        self.tools.iter().find(|t| t.name == Cow::Borrowed(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_assets() {
        let ours: Vec<&str> = ToolKind::ALL.iter().map(|k| k.name()).collect();
        assert_eq!(ours, assets::TOOL_NAMES);
        for k in ToolKind::ALL {
            assert_eq!(ToolKind::from_name(k.name()), Some(k));
            assert!(k.name().len() <= 64);
            assert!(assets::tool_description(k.name()).is_some(), "{}", k.name());
        }
        assert_eq!(ToolKind::from_name("search_court_practice"), None);
    }

    #[test]
    fn group_filtering() {
        let set = ToolSet::for_groups(&[ToolGroup::Core]);
        assert_eq!(set.tools().len(), 5);
        assert!(set.resolve("sudact_search").is_some());
        assert!(set.resolve("sudact_sample_start").is_none());
        let all = ToolSet::for_groups(&[ToolGroup::Service, ToolGroup::Core, ToolGroup::Stats]);
        assert_eq!(all.tools().len(), 11);
        // Один и тот же набор разделяется.
        let again = ToolSet::for_groups(&[ToolGroup::Core, ToolGroup::Stats, ToolGroup::Service]);
        assert!(Arc::ptr_eq(&all, &again));
        assert!(ToolSet::for_groups(&[]).tools().is_empty());
        assert!(all.disabled_names().is_empty());
        assert!(!set.group_enabled(ToolGroup::Stats));
        assert_eq!(
            set.disabled_names(),
            [
                "sudact_find_candidates",
                "sudact_sample_start",
                "sudact_sample_status",
                "sudact_sample_rows",
                "sudact_status",
                "sudact_guide"
            ]
        );
    }

    #[test]
    fn schemas_are_self_contained_objects() {
        for k in ToolKind::ALL {
            let t = k.definition();
            assert_eq!(t.input_schema["type"], "object", "{}", k.name());
            let out = t.output_schema.as_ref().expect("outputSchema");
            assert_eq!(out["type"], "object", "{}", k.name());
            // Ссылки только внутрь схемы.
            let s = serde_json::to_string(&*t.input_schema).unwrap()
                + &serde_json::to_string(&**out).unwrap();
            for (i, _) in s.match_indices("\"$ref\":\"") {
                assert!(s[i + 8..].starts_with("#/"), "{}: внешняя ссылка", k.name());
            }
        }
    }

    #[test]
    fn tools_list_is_compact() {
        let all: Vec<Tool> = ToolKind::ALL.iter().map(|k| k.definition()).collect();
        let size = serde_json::to_string(&all).unwrap().chars().count();
        let out: usize = all
            .iter()
            .map(|t| {
                serde_json::to_string(&t.output_schema)
                    .unwrap()
                    .chars()
                    .count()
            })
            .sum();
        eprintln!("tools/list: {size} символов, из них схемы выхода {out}");
        // Схемы выхода без описаний; поле с именем description сохраняется.
        let s = serde_json::to_string(&ToolKind::Guide.definition().output_schema).unwrap();
        assert!(s.contains("\"content\""));
        // Модель видит имя, описание и схему входа; схема выхода нужна клиенту
        // для проверки structuredContent и в контекст модели не идёт.
        let for_model = size - out;
        assert!(
            for_model < 25_000,
            "описания и схемы входа слишком велики: {for_model}"
        );
        assert!(size < 60_000, "tools/list слишком велик: {size}");
    }
}
