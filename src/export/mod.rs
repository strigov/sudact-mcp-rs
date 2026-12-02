//! Выгрузка актов файлами (`sudact_export`): состав набора, папка на диске,
//! ссылки для скачивания.
//!
//! Полный текст акта в контексте модели дорог, поэтому акты можно отдать
//! файлами. Набор («bundle») один и тот же при любой доставке:
//!
//! - `README.md` — что это, дата, оговорки об источнике, для выгрузки задания —
//!   параметры выборки, формула веса и обязательная оговорка «Оценочная
//!   статистика по доступной выборке, не генеральная.»;
//! - `index.csv` — оглавление для Excel (UTF-8 с BOM, разделитель «;»);
//! - `index.md` — то же таблицей;
//! - `acts/<раздел>_<doc_id>.md|txt` — акты ([`act_markdown`] или [`act_plain`]).
//!
//! Доставка задаётся при запуске по транспорту ([`ExportConfig`]):
//!
//! - **stdio и командная строка** — папка `<каталог выгрузок>/<набор>/` на
//!   диске ([`files`]); модель читает файлы своими средствами. Существующая
//!   папка не перезаписывается: берётся имя с суффиксом `-2`, `-3`…;
//! - **HTTP** — ссылки `/x/<токен>/<файл>` ([`links`]): набор и `bundle.zip`
//!   лежат в каталоге выгрузок сервера под случайным токеном, срок жизни
//!   ограничен, общий объём — тоже (старые наборы вытесняются).
//!
//! Что хранится: набор, который попросил пользователь, — тексты актов,
//! оглавление и для выгрузки задания его параметры (как в отчёте задания).
//! Чего в наборе нет: того, что пользователь передал текстом, — неудавшийся
//! элемент `items` назван в `README.md` проверенной ссылкой, `doc_id` или
//! номером в списке. Наборы по ссылке живут не дольше срока выгрузки (по
//! умолчанию 24 ч, как задание после завершения, architecture.md, 7), а
//! выгрузка задания — ещё и не дольше самого задания; удаляются
//! обслуживанием. Папки stdio — файлы пользователя: сервер их не удаляет.
//! В журнал не попадают ни токены, ни имена наборов, ни идентификаторы актов.
//!
//! [`act_markdown`]: crate::services::markdown::act_markdown
//! [`act_plain`]: crate::services::markdown::act_plain

pub mod bundle;
pub mod files;
pub mod links;

use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};

pub use bundle::{ActEntry, Bundle, BundleFile, BundleSpec, JobMeta};
pub use links::{JobBound, JobTag, LinkStore, LiveJobs, Published, Served};

/// Каталог выгрузок по умолчанию (stdio): относительно рабочего каталога процесса.
pub const DEFAULT_EXPORT_DIR: &str = "sudact-export";

/// Срок жизни выгрузки по ссылке по умолчанию.
pub const DEFAULT_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Потолок общего объёма выгрузок по ссылке: 500 МиБ.
pub const DEFAULT_CAP_BYTES: u64 = 500 * 1024 * 1024;

/// Как часто обслуживание удаляет истёкшие выгрузки.
pub const CLEANUP_EVERY: Duration = Duration::from_secs(10 * 60);

/// Наибольшая длина имени набора.
pub const MAX_NAME_CHARS: usize = 60;

/// Как сервер доставляет выгрузку.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportConfig {
    /// Папка на диске: `<dir>/<набор>/` (stdio, команда `export`).
    Files { dir: PathBuf },
    /// Ссылки для скачивания (HTTP).
    Link(LinkStore),
}

impl Default for ExportConfig {
    fn default() -> Self {
        ExportConfig::Files {
            dir: PathBuf::from(DEFAULT_EXPORT_DIR),
        }
    }
}

/// `n` случайных байт в шестнадцатеричном виде (системный генератор).
pub fn random_hex(n: usize) -> std::io::Result<String> {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf)
        .map_err(|e| std::io::Error::other(format!("системный генератор случайных чисел: {e}")))?;
    Ok(hex::encode(buf))
}

/// Имя набора по умолчанию: `sudact-ГГГГММДД-xxxxxx`.
pub fn default_name(now: DateTime<Utc>) -> std::io::Result<String> {
    Ok(format!(
        "sudact-{}-{}",
        now.format("%Y%m%d"),
        random_hex(3)?
    ))
}

/// Латиница для кириллической буквы (строчной).
fn translit(c: char) -> Option<&'static str> {
    Some(match c {
        'а' => "a",
        'б' => "b",
        'в' => "v",
        'г' => "g",
        'д' => "d",
        'е' | 'ё' | 'э' => "e",
        'ж' => "zh",
        'з' => "z",
        'и' => "i",
        'й' | 'ы' => "y",
        'к' => "k",
        'л' => "l",
        'м' => "m",
        'н' => "n",
        'о' => "o",
        'п' => "p",
        'р' => "r",
        'с' => "s",
        'т' => "t",
        'у' => "u",
        'ф' => "f",
        'х' => "kh",
        'ц' => "ts",
        'ч' => "ch",
        'ш' => "sh",
        'щ' => "shch",
        'ъ' | 'ь' => "",
        'ю' => "yu",
        'я' => "ya",
        _ => return None,
    })
}

/// Имя набора в безопасном виде: `[a-z0-9._-]`, не длиннее
/// [`MAX_NAME_CHARS`]. Кириллица переводится в латиницу, прочие знаки — в
/// `-`; повторные `-` схлопываются, `-` и `.` по краям убираются (имя не
/// бывает скрытой папкой, `.` или `..`). Пусто после очистки — `None`.
pub fn sanitize_name(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars().flat_map(char::to_lowercase) {
        match c {
            'a'..='z' | '0'..='9' | '.' | '_' => out.push(c),
            '-' => out.push('-'),
            c => match translit(c) {
                Some(t) => out.push_str(t),
                None => out.push('-'),
            },
        }
    }
    let mut collapsed = String::with_capacity(out.len());
    for c in out.chars() {
        if c == '-' && collapsed.ends_with('-') {
            continue;
        }
        collapsed.push(c);
    }
    let trim = |s: &str| s.trim_matches(|c| c == '-' || c == '.').to_string();
    let mut name = trim(&collapsed);
    if name.len() > MAX_NAME_CHARS {
        name.truncate(MAX_NAME_CHARS);
        name = trim(&name);
    }
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn names_are_sanitized() {
        assert_eq!(
            sanitize_name("neustoyka-2025").as_deref(),
            Some("neustoyka-2025")
        );
        assert_eq!(
            sanitize_name("Неустойка 333 ГК").as_deref(),
            Some("neustoyka-333-gk")
        );
        assert_eq!(
            sanitize_name("../../etc/passwd").as_deref(),
            Some("etc-passwd")
        );
        assert_eq!(sanitize_name(".hidden").as_deref(), Some("hidden"));
        assert_eq!(sanitize_name("a  //  b").as_deref(), Some("a-b"));
        assert_eq!(sanitize_name("v1.2_final").as_deref(), Some("v1.2_final"));
        assert_eq!(sanitize_name("..."), None);
        assert_eq!(sanitize_name("   "), None);
        assert_eq!(sanitize_name("«»"), None);
        let long = sanitize_name(&"я".repeat(100)).unwrap();
        assert_eq!(long.len(), MAX_NAME_CHARS);
        assert!(long.chars().all(|c| c.is_ascii_lowercase()));
        let tail = sanitize_name(&format!("{}-x", "a".repeat(59))).unwrap();
        assert_eq!(tail, "a".repeat(59));
        for n in ["Дело № А40-1/2025", "C:\\Users\\x", "a\nb\tc"] {
            let s = sanitize_name(n).unwrap();
            assert!(
                s.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c)),
                "{s}"
            );
        }
    }

    #[test]
    fn default_name_shape() {
        let now = Utc.with_ymd_and_hms(2026, 12, 2, 10, 0, 0).unwrap();
        let n = default_name(now).unwrap();
        assert!(n.starts_with("sudact-20261202-"), "{n}");
        assert_eq!(n.len(), "sudact-20261202-".len() + 6);
        assert_eq!(sanitize_name(&n).as_deref(), Some(n.as_str()));
        assert_ne!(default_name(now).unwrap(), n);
        assert_eq!(random_hex(32).unwrap().len(), 64);
    }
}
