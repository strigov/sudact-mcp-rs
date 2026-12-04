//! Перечень инструментов (architecture.md, 8.1): имена, группы, заголовки,
//! аннотации, схемы входа и выхода.
//!
//! Описания берутся из `assets::tool_description`, схемы — из типов `api`
//! теми же функциями `rmcp`, что и у макросов SDK (JSON Schema 2020-12).
//!
//! Определения инструментов клиент с полной загрузкой (claude.ai, Desktop,
//! телефон) передаёт модели при каждом запросе, поэтому они ужаты:
//!
//! - схема входа приводится к минимальному самодостаточному виду
//!   ([`slim_input`]): без `$defs`, описаний полей, `default` и `format`; как
//!   заполнять параметры, сказано в описании инструмента;
//! - схема выхода (`outputSchema`) публикуется только с `--structured-output`:
//!   клиент, получив `structuredContent`, отдаёт модели его вместо текста, а
//!   наш текст компактнее JSON.
//!
//! Список строится один раз на каждый набор включённых групп и значение
//! `--structured-output` и дальше только клонируется.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use rmcp::handler::server::tool::{schema_for_input, schema_for_output};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    Export,
    FindCandidates,
    SampleStart,
    SampleStatus,
    SampleRows,
    Status,
    Guide,
}

impl ToolKind {
    /// Все инструменты в порядке architecture.md, 8.1.
    pub const ALL: [ToolKind; 12] = [
        ToolKind::Search,
        ToolKind::GetDecision,
        ToolKind::FindCase,
        ToolKind::FindCourt,
        ToolKind::ListFilters,
        ToolKind::Export,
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
            ToolKind::Export => "sudact_export",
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
            | ToolKind::ListFilters
            | ToolKind::Export => ToolGroup::Core,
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
            ToolKind::Export => "Выгрузка актов в файлы",
            ToolKind::FindCandidates => "Кандидаты в редкие решения",
            ToolKind::SampleStart => "Запуск сбора выборки",
            ToolKind::SampleStatus => "Состояние сбора выборки",
            ToolKind::SampleRows => "Строки выборки",
            ToolKind::Status => "Состояние сервера и источника",
            ToolKind::Guide => "Методика работы с sudact",
        }
    }

    /// Инструмент ничего не меняет. Исключения: запуск сбора выборки создаёт
    /// задание (повторный запуск возвращает то же задание), выгрузка пишет
    /// файлы (каждый вызов — новый набор, чужие файлы не трогаются).
    pub fn read_only(self) -> bool {
        !matches!(self, ToolKind::SampleStart | ToolKind::Export)
    }

    /// Инструмент обращается к sudact (открытый мир).
    pub fn open_world(self) -> bool {
        matches!(
            self,
            ToolKind::Search
                | ToolKind::GetDecision
                | ToolKind::FindCase
                | ToolKind::FindCourt
                | ToolKind::Export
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

    /// Схема входа в минимальном виде ([`slim_input`]).
    pub fn input_schema(self) -> Arc<JsonObject> {
        match self {
            ToolKind::Search => input::<SearchInput>(),
            ToolKind::GetDecision => input::<DecisionInput>(),
            ToolKind::FindCase => input::<FindCaseInput>(),
            ToolKind::FindCourt => input::<FindCourtInput>(),
            ToolKind::ListFilters => input::<ListFiltersInput>(),
            ToolKind::Export => input::<ExportInput>(),
            ToolKind::FindCandidates => input::<FindCandidatesInput>(),
            ToolKind::SampleStart => input::<SampleStartInput>(),
            ToolKind::SampleStatus => input::<SampleStatusInput>(),
            ToolKind::SampleRows => input::<SampleRowsInput>(),
            ToolKind::Status => input::<StatusInput>(),
            ToolKind::Guide => input::<GuideInput>(),
        }
    }

    /// Схема выхода без описаний полей (только при `--structured-output`).
    pub fn output_schema(self) -> Arc<JsonObject> {
        fn output<O: JsonSchema + 'static>() -> Arc<JsonObject> {
            compact_output(schema_for_output::<O>())
        }
        match self {
            ToolKind::Search => output::<SearchOutput>(),
            ToolKind::GetDecision => output::<DecisionOutput>(),
            ToolKind::FindCase => output::<FindCaseOutput>(),
            ToolKind::FindCourt => output::<FindCourtOutput>(),
            ToolKind::ListFilters => output::<ListFiltersOutput>(),
            ToolKind::Export => output::<ExportOutput>(),
            ToolKind::FindCandidates => output::<FindCandidatesOutput>(),
            ToolKind::SampleStart => output::<SampleStartOutput>(),
            ToolKind::SampleStatus => output::<SampleStatusOutput>(),
            ToolKind::SampleRows => output::<SampleRowsOutput>(),
            ToolKind::Status => output::<StatusOutput>(),
            ToolKind::Guide => output::<GuideOutput>(),
        }
    }

    /// Определение инструмента для `tools/list`. `structured` — публиковать
    /// `outputSchema` (ответы тогда несут `structuredContent`).
    pub fn definition(self, structured: bool) -> Tool {
        let tool = Tool::new(self.name(), self.description(), self.input_schema())
            .with_title(self.title())
            .with_annotations(self.annotations());
        if structured {
            tool.with_raw_output_schema(self.output_schema())
        } else {
            tool
        }
    }
}

/// Схема входа. Корень обязан быть объектом; иначе — ошибка в журнал и
/// пустая схема объекта (такого быть не должно: проверяется тестами).
fn input<T: JsonSchema + 'static>() -> Arc<JsonObject> {
    match schema_for_input::<T>() {
        Ok(s) => Arc::new(slim_input(&s)),
        Err(e) => {
            tracing::error!(error = %e, schema = std::any::type_name::<T>(), "схема входа не объект");
            let mut o = JsonObject::new();
            o.insert("type".into(), "object".into());
            Arc::new(o)
        }
    }
}

/// Свойства, у которых сохраняются границы числа (`minimum`, `maximum`).
const BOUNDED: [&str; 3] = ["limit", "n", "offset"];

/// Глубина вложенности схемы, дальше которой разбор не идёт (страховка от
/// рекурсивных типов; во входах инструментов их нет).
const MAX_SCHEMA_DEPTH: usize = 32;

/// Схема входа в минимальном самодостаточном виде: модель видит её целиком
/// при каждом запросе, если клиент загружает определения сразу.
///
/// - ссылки `$ref` на `$defs` подставляются, `$defs` и `$schema` убираются;
/// - необязательность не выражается в схеме: `anyOf [X, {type: null}]` → `X`,
///   `type: [T, "null"]` → `T` (необязательные поля и так не в `required`);
/// - перечисление с описаниями вариантов (`oneOf` из `const`) → `enum`;
/// - убираются описания, заголовки, `default`, `format`, `nullable`: как
///   заполнять параметры, сказано в описании инструмента (`assets/tools`);
/// - остаются `type`, `enum`, `items`, `properties`, `required`,
///   `additionalProperties` и границы чисел у [`BOUNDED`].
///
/// Аргументы по-прежнему проверяет `serde` (`deny_unknown_fields`, типы).
pub fn slim_input(schema: &JsonObject) -> JsonObject {
    let defs = schema
        .get("$defs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    match slim(&Value::Object(schema.clone()), &defs, None, 0) {
        Value::Object(mut m) => {
            m.entry("type").or_insert_with(|| "object".into());
            m
        }
        _ => {
            let mut o = JsonObject::new();
            o.insert("type".into(), "object".into());
            o
        }
    }
}

fn is_null_schema(v: &Value) -> bool {
    v.get("type").and_then(Value::as_str) == Some("null")
}

/// Ветви вида `{const, type}` или `{enum, type}` одного типа → `{type, enum}`.
fn as_enum(branches: &[Value]) -> Option<Value> {
    let mut ty: Option<&Value> = None;
    let mut values: Vec<Value> = Vec::new();
    for b in branches {
        let m = b.as_object()?;
        if m.keys()
            .any(|k| !matches!(k.as_str(), "const" | "enum" | "type"))
        {
            return None;
        }
        let t = m.get("type")?;
        if ty.is_some_and(|prev| prev != t) {
            return None;
        }
        ty = Some(t);
        match (m.get("const"), m.get("enum")) {
            (Some(c), None) => values.push(c.clone()),
            (None, Some(Value::Array(e))) => values.extend(e.iter().cloned()),
            _ => return None,
        }
    }
    let mut out = JsonObject::new();
    out.insert("type".into(), ty?.clone());
    out.insert("enum".into(), Value::Array(values));
    Some(Value::Object(out))
}

fn slim(v: &Value, defs: &JsonObject, prop: Option<&str>, depth: usize) -> Value {
    let Value::Object(map) = v else {
        return v.clone();
    };
    if depth > MAX_SCHEMA_DEPTH {
        return Value::Object(JsonObject::new());
    }
    if let Some(target) = map
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/$defs/"))
        .and_then(|name| defs.get(name))
    {
        return slim(target, defs, prop, depth + 1);
    }
    for key in ["anyOf", "oneOf"] {
        let Some(Value::Array(branches)) = map.get(key) else {
            continue;
        };
        let kept: Vec<Value> = branches
            .iter()
            .filter(|b| !is_null_schema(b))
            .map(|b| slim(b, defs, prop, depth + 1))
            .collect();
        if let [only] = kept.as_slice() {
            return only.clone();
        }
        if let Some(e) = as_enum(&kept) {
            return e;
        }
        let mut out = JsonObject::new();
        out.insert(key.into(), Value::Array(kept));
        return Value::Object(out);
    }
    let bounded = prop.is_some_and(|p| BOUNDED.contains(&p));
    let mut out = JsonObject::new();
    for (k, val) in map {
        let kept = match k.as_str() {
            "type" => match val {
                Value::Array(types) => {
                    let t: Vec<Value> = types
                        .iter()
                        .filter(|t| t.as_str() != Some("null"))
                        .cloned()
                        .collect();
                    match t.as_slice() {
                        [one] => one.clone(),
                        _ => Value::Array(t),
                    }
                }
                other => other.clone(),
            },
            "enum" => match val {
                Value::Array(e) => {
                    Value::Array(e.iter().filter(|x| !x.is_null()).cloned().collect())
                }
                other => other.clone(),
            },
            "const" | "required" => val.clone(),
            "properties" => match val {
                Value::Object(props) => Value::Object(
                    props
                        .iter()
                        .map(|(name, s)| (name.clone(), slim(s, defs, Some(name), depth + 1)))
                        .collect(),
                ),
                other => other.clone(),
            },
            "items" | "additionalProperties" => slim(val, defs, None, depth + 1),
            "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" if bounded => {
                val.clone()
            }
            _ => continue,
        };
        out.insert(k.clone(), kept);
    }
    Value::Object(out)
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
    structured: bool,
    tools: Vec<Tool>,
}

impl ToolSet {
    fn build(groups: GroupSet, structured: bool) -> ToolSet {
        let tools = ToolKind::ALL
            .into_iter()
            .filter(|k| groups.contains(k.group()))
            .map(|k| k.definition(structured))
            .collect();
        ToolSet {
            groups,
            structured,
            tools,
        }
    }

    /// Набор для групп; `structured` — публиковать `outputSchema`. Строится
    /// один раз на процесс для каждой пары и затем разделяется.
    pub fn for_groups(groups: &[ToolGroup], structured: bool) -> Arc<ToolSet> {
        type Cache = Mutex<HashMap<(GroupSet, bool), Arc<ToolSet>>>;
        static CACHE: OnceLock<Cache> = OnceLock::new();
        let key = (GroupSet::from_groups(groups), structured);
        let mut cache = CACHE
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache
            .entry(key)
            .or_insert_with(|| Arc::new(ToolSet::build(key.0, key.1)))
            .clone()
    }

    /// Публикуются ли схемы выхода (`--structured-output`).
    pub fn structured(&self) -> bool {
        self.structured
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
    use rmcp::handler::server::tool::schema_for_input;
    use serde_json::json;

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
        let set = ToolSet::for_groups(&[ToolGroup::Core], false);
        assert_eq!(set.tools().len(), 6);
        assert!(set.resolve("sudact_export").is_some());
        assert!(set.resolve("sudact_search").is_some());
        assert!(set.resolve("sudact_sample_start").is_none());
        let all = ToolSet::for_groups(
            &[ToolGroup::Service, ToolGroup::Core, ToolGroup::Stats],
            false,
        );
        assert_eq!(all.tools().len(), 12);
        // Один и тот же набор разделяется.
        let again = ToolSet::for_groups(
            &[ToolGroup::Core, ToolGroup::Stats, ToolGroup::Service],
            false,
        );
        assert!(Arc::ptr_eq(&all, &again));
        // Со схемами выхода — свой набор.
        let structured = ToolSet::for_groups(
            &[ToolGroup::Core, ToolGroup::Stats, ToolGroup::Service],
            true,
        );
        assert!(!Arc::ptr_eq(&all, &structured));
        assert!(structured.structured() && !all.structured());
        assert!(all.tools().iter().all(|t| t.output_schema.is_none()));
        assert!(structured.tools().iter().all(|t| t.output_schema.is_some()));
        assert!(ToolSet::for_groups(&[], false).tools().is_empty());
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

    /// Схема входа, как её строит SDK, до ужатия.
    fn raw_input(k: ToolKind) -> Arc<JsonObject> {
        fn raw<T: JsonSchema + 'static>() -> Arc<JsonObject> {
            schema_for_input::<T>().expect("схема входа")
        }
        match k {
            ToolKind::Search => raw::<SearchInput>(),
            ToolKind::GetDecision => raw::<DecisionInput>(),
            ToolKind::FindCase => raw::<FindCaseInput>(),
            ToolKind::FindCourt => raw::<FindCourtInput>(),
            ToolKind::ListFilters => raw::<ListFiltersInput>(),
            ToolKind::Export => raw::<ExportInput>(),
            ToolKind::FindCandidates => raw::<FindCandidatesInput>(),
            ToolKind::SampleStart => raw::<SampleStartInput>(),
            ToolKind::SampleStatus => raw::<SampleStatusInput>(),
            ToolKind::SampleRows => raw::<SampleRowsInput>(),
            ToolKind::Status => raw::<StatusInput>(),
            ToolKind::Guide => raw::<GuideInput>(),
        }
    }

    fn keys(v: &Value) -> Vec<String> {
        v.as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn input_value(k: ToolKind) -> Value {
        Value::Object((*k.input_schema()).clone())
    }

    #[test]
    fn schemas_are_self_contained_objects() {
        for k in ToolKind::ALL {
            let t = k.definition(true);
            assert_eq!(t.input_schema["type"], "object", "{}", k.name());
            let out = t.output_schema.as_ref().expect("outputSchema");
            assert_eq!(out["type"], "object", "{}", k.name());
            // Ссылки только внутрь схемы выхода; во входе их нет совсем.
            let s = serde_json::to_string(&**out).unwrap();
            for (i, _) in s.match_indices("\"$ref\":\"") {
                assert!(s[i + 8..].starts_with("#/"), "{}: внешняя ссылка", k.name());
            }
            assert!(k.definition(false).output_schema.is_none(), "{}", k.name());
        }
    }

    /// Ужатая схема входа: без ссылок, описаний и шума; поля, обязательность и
    /// запрет лишних полей — как в исходной.
    #[test]
    fn input_schemas_are_slim_and_keep_the_contract() {
        for k in ToolKind::ALL {
            let slim = input_value(k);
            let raw = Value::Object((*raw_input(k)).clone());
            let s = serde_json::to_string(&slim).unwrap();
            for noise in [
                "$ref",
                "$defs",
                "$schema",
                "\"description\"",
                "\"title\"",
                "\"default\"",
                // Ключевое слово `format` (строка: "uint32"); параметр с
                // именем format (`sudact_export`) — объект и шумом не считается.
                "\"format\":\"",
                "\"nullable\"",
                "anyOf",
                "oneOf",
                "\"null\"",
            ] {
                assert!(!s.contains(noise), "{}: {noise} в {s}", k.name());
            }
            assert_eq!(slim["type"], "object", "{}", k.name());
            assert_eq!(slim["additionalProperties"], false, "{}", k.name());
            assert_eq!(
                keys(&slim["properties"]),
                keys(&raw["properties"]),
                "{}",
                k.name()
            );
            assert_eq!(slim.get("required"), raw.get("required"), "{}", k.name());
        }

        let search = input_value(ToolKind::Search);
        assert_eq!(
            search["properties"]["scope"],
            json!({"type": "string", "enum": ["all", "regular", "magistrate", "arbitral", "vsrf", "law"]})
        );
        assert_eq!(search["properties"]["query"], json!({"type": "string"}));
        assert_eq!(
            search["properties"]["limit"],
            json!({"type": "integer", "minimum": 1, "maximum": 50})
        );

        let decision = input_value(ToolKind::GetDecision);
        assert_eq!(
            decision["properties"]["view"],
            json!({"type": "string", "enum": ["full", "head", "operative"]})
        );
        assert_eq!(
            decision["properties"]["section"],
            json!({"type": "string", "enum": ["regular", "magistrate", "arbitral", "vsrf", "law"]})
        );
        assert_eq!(
            decision["properties"]["offset"],
            json!({"type": "integer", "minimum": 0})
        );
        assert_eq!(
            decision["properties"]["max_chars"],
            json!({"type": "integer"})
        );
        assert_eq!(decision["required"], json!(["url_or_id"]));

        let start = input_value(ToolKind::SampleStart);
        assert_eq!(
            start["properties"]["n"],
            json!({"type": "integer", "minimum": 1, "maximum": 200})
        );
        assert_eq!(start["properties"]["seed"], json!({"type": "integer"}));
        assert_eq!(
            start["properties"]["mode"]["enum"],
            json!(["auto", "random_pages", "random", "stratified", "by_region"])
        );
        let candidates = input_value(ToolKind::FindCandidates);
        assert_eq!(
            candidates["properties"]["queries"],
            json!({"type": "array", "items": {"type": "string"}})
        );

        let export = input_value(ToolKind::Export);
        assert_eq!(
            export["properties"]["items"],
            json!({"type": "array", "items": {"type": "string"}})
        );
        assert_eq!(
            export["properties"]["text"],
            json!({"type": "string", "enum": ["full", "operative"]})
        );
        assert_eq!(
            export["properties"]["format"],
            json!({"type": "string", "enum": ["md", "txt"]})
        );
        assert_eq!(export["properties"]["job_id"], json!({"type": "string"}));
        assert!(export.get("required").is_none());
    }

    #[test]
    fn export_annotations() {
        let a = ToolKind::Export.annotations();
        assert_eq!(a.title.as_deref(), Some("Выгрузка актов в файлы"));
        assert_eq!(a.read_only_hint, Some(false));
        assert_eq!(a.destructive_hint, Some(false));
        assert_eq!(a.idempotent_hint, Some(true));
        assert_eq!(a.open_world_hint, Some(true));
        assert_eq!(ToolKind::Export.group(), ToolGroup::Core);
        assert!(ToolKind::Export.interactive());
    }

    #[test]
    fn slim_handles_refs_options_and_enums() {
        let raw = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "X",
            "description": "корень",
            "type": "object",
            "additionalProperties": false,
            "$defs": {
                "Kind": {"description": "вид", "oneOf": [
                    {"const": "a", "type": "string", "description": "А"},
                    {"enum": ["b", "c"], "type": "string"}
                ]},
                "Inner": {"type": "object", "properties": {
                    "k": {"$ref": "#/$defs/Kind"}
                }, "required": ["k"]}
            },
            "properties": {
                "kind": {"anyOf": [{"$ref": "#/$defs/Kind"}, {"type": "null"}], "default": null},
                "inner": {"$ref": "#/$defs/Inner", "description": "вложенный"},
                "list": {"type": ["array", "null"], "items": {"$ref": "#/$defs/Kind"}},
                "n": {"type": ["integer", "null"], "format": "uint32", "minimum": 1, "maximum": 9},
                "m": {"type": ["integer", "null"], "format": "uint32", "minimum": 0},
                "flag": {"type": "boolean", "nullable": true, "examples": [true]},
                "mixed": {"anyOf": [{"type": "string"}, {"type": "integer"}]}
            },
            "required": ["inner"]
        });
        let Value::Object(raw) = raw else {
            unreachable!("объект")
        };
        let slim = Value::Object(slim_input(&raw));
        let kind = json!({"type": "string", "enum": ["a", "b", "c"]});
        assert_eq!(
            slim,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "kind": kind,
                    "inner": {"type": "object", "properties": {"k": kind}, "required": ["k"]},
                    "list": {"type": "array", "items": kind},
                    "n": {"type": "integer", "minimum": 1, "maximum": 9},
                    "m": {"type": "integer"},
                    "flag": {"type": "boolean"},
                    "mixed": {"anyOf": [{"type": "string"}, {"type": "integer"}]}
                },
                "required": ["inner"]
            })
        );
    }

    /// Описания полей из схемы убраны: каждый параметр обязан быть назван в
    /// описании инструмента (`assets/tools`).
    #[test]
    fn every_parameter_is_named_in_the_description() {
        let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
        for k in ToolKind::ALL {
            let text = k.description();
            for p in keys(&input_value(k)["properties"]) {
                let named = text.match_indices(p.as_str()).any(|(i, _)| {
                    let before = text[..i].chars().next_back();
                    let after = text[i + p.len()..].chars().next();
                    !before.is_some_and(is_ident) && !after.is_some_and(is_ident)
                });
                assert!(named, "{}: параметр {p} не назван в описании", k.name());
            }
        }
    }

    /// Что видит модель при полной загрузке определений: описание и схема
    /// входа. Схема выхода в контекст модели не идёт и по умолчанию не
    /// публикуется.
    #[test]
    fn model_visible_definitions_are_small() {
        let (mut descriptions, mut inputs) = (0usize, 0usize);
        for k in ToolKind::ALL {
            let t = k.definition(false);
            let d = t.description.as_deref().unwrap_or_default().chars().count();
            let i = serde_json::to_string(&*t.input_schema)
                .unwrap()
                .chars()
                .count();
            eprintln!("{}: описание {d}, схема входа {i}", k.name());
            descriptions += d;
            inputs += i;
        }
        let list = |structured: bool| {
            let all: Vec<Tool> = ToolKind::ALL
                .iter()
                .map(|k| k.definition(structured))
                .collect();
            serde_json::to_string(&all).unwrap().chars().count()
        };
        let (plain, structured) = (list(false), list(true));
        eprintln!(
            "всего: описания {descriptions}, схемы входа {inputs}, вместе {}; \
             tools/list {plain} символов, со схемами выхода {structured}",
            descriptions + inputs
        );
        // Пределы описаний — те же, что в тестах `assets`: до 7 000 вместе.
        assert!(descriptions <= 7_000, "описания велики: {descriptions}");
        assert!(inputs <= 4_000, "схемы входа велики: {inputs}");
        assert!(
            descriptions + inputs <= 11_000,
            "описания и схемы входа велики: {}",
            descriptions + inputs
        );
        assert!(plain < 14_000, "tools/list слишком велик: {plain}");
        assert!(
            structured < 50_000,
            "tools/list со схемами выхода: {structured}"
        );
        // Схемы выхода без описаний; поле с именем content сохраняется.
        let s = serde_json::to_string(&*ToolKind::Guide.output_schema()).unwrap();
        assert!(s.contains("\"content\""));
        assert!(!s.contains("\"description\":\""));
    }
}
