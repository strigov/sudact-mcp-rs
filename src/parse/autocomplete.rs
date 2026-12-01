//! Ответ автодополнения `/autocomplete/<раздел>/<поле>/?term=…`.

use serde_json::Value;

use super::ParseError;

/// Варианты автодополнения: JSON-массив строк (так отвечает сайт), допускается
/// и массив объектов с полями `label`/`value`. Значения обрезаются по краям,
/// пустые и повторы отбрасываются; порядок сайта сохраняется.
pub fn parse_autocomplete(body: &str) -> Result<Vec<String>, ParseError> {
    let value: Value = serde_json::from_str(body.trim_start_matches('\u{feff}').trim())
        .map_err(|_| ParseError::new("ответ автодополнения — не JSON"))?;
    let Value::Array(items) = value else {
        return Err(ParseError::new("ответ автодополнения — не массив"));
    };
    let mut out: Vec<String> = Vec::new();
    for item in &items {
        let text = match item {
            Value::String(s) => Some(s.as_str()),
            Value::Object(o) => ["label", "value"]
                .iter()
                .filter_map(|k| o.get(*k).and_then(Value::as_str))
                .find(|s| !s.trim().is_empty()),
            _ => None,
        }
        .ok_or_else(|| ParseError::new("элемент ответа автодополнения неожиданного вида"))?;
        let text = text.trim();
        if !text.is_empty() && !out.iter().any(|s| s == text) {
            out.push(text.to_string());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants() {
        assert_eq!(
            parse_autocomplete(r#"["Статья 333. Уменьшение неустойки(ГК РФ)", " ", "Статья 333. Уменьшение неустойки(ГК РФ)"]"#)
                .unwrap(),
            vec!["Статья 333. Уменьшение неустойки(ГК РФ)"]
        );
        assert_eq!(
            parse_autocomplete(
                r#"[{"label": "Иванов И.И.", "value": "Иванов"}, {"value": "Петров"}]"#
            )
            .unwrap(),
            vec!["Иванов И.И.", "Петров"]
        );
        assert!(parse_autocomplete("[]").unwrap().is_empty());
        assert!(parse_autocomplete("<html>captcha</html>").is_err());
        assert!(parse_autocomplete(r#"{"a": 1}"#).is_err());
        assert!(parse_autocomplete("[1]").is_err());
    }
}
