//! Скилл `sudact-stats` из встроенных файлов (architecture.md, 10; SEP-2640).
//!
//! У каталога скиллов SDK (`SkillCatalog`, фича `skills-fs`) нет конструктора
//! из памяти, поэтому здесь повторено то же поведение для файлов из
//! `assets::skill_files()`:
//!
//! - `skills/list` и `skills/get` — одна запись, `skill://sudact-stats/SKILL.md`,
//!   с разобранной шапкой `SKILL.md` и перечнем файлов (`sha256`, размер);
//! - `resources/list` — все файлы скилла; `resources/read` — их текст;
//! - `resources/directory/read` — прямые потомки каталога скилла.
//!
//! Шапка `SKILL.md` разбирается маленьким разборщиком без зависимости от YAML:
//! строки `ключ: значение` между `---`, кавычки, блоки `>` и `|`, списки `- …`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use rmcp::model::{
    DIRECTORY_MIME_TYPE, JsonObject, ReadResourceResult, Resource, ResourceContents, SKILL_MD,
    Skill, SkillFrontmatter, SkillResource, SkillResources,
};
use serde_json::Value;

use crate::assets::{self, SKILL_NAME, SkillFile};

const URI_SCHEME: &str = "skill://";
const MARKDOWN: &str = "text/markdown";

/// Файл скилла, готовый к выдаче.
#[derive(Debug, Clone)]
struct Entry {
    uri: String,
    path: &'static str,
    content: &'static str,
    mime: &'static str,
}

/// Скилл и его файлы. Строится один раз на процесс.
#[derive(Debug)]
pub struct SkillSet {
    skill: Option<Skill>,
    entries: Vec<Entry>,
    /// Каталог (URI без завершающей `/`) → прямые потомки.
    dirs: BTreeMap<String, Vec<Resource>>,
}

/// Скилл сервера.
pub fn skill_set() -> &'static SkillSet {
    static SET: OnceLock<SkillSet> = OnceLock::new();
    SET.get_or_init(|| SkillSet::build(SKILL_NAME, assets::skill_files()))
}

/// URI `SKILL.md` скилла сервера.
pub fn skill_uri() -> String {
    format!("{URI_SCHEME}{}/{SKILL_MD}", encode_path(SKILL_NAME))
}

impl SkillSet {
    /// Собирает скилл из файлов. Ошибка шапки или проверки записи — в журнал;
    /// тогда `skills/list` пуст, а файлы остаются доступны как ресурсы.
    pub fn build(name: &str, files: &[SkillFile]) -> SkillSet {
        let root = format!("{URI_SCHEME}{}", encode_path(name));
        let entries: Vec<Entry> = files
            .iter()
            .map(|f| Entry {
                uri: format!("{root}/{}", encode_path(f.path)),
                path: f.path,
                content: f.content,
                mime: mime_type_of(f.path),
            })
            .collect();
        let skill = Self::build_skill(&root, &entries);
        let dirs = Self::build_dirs(&root, &entries);
        SkillSet {
            skill,
            entries,
            dirs,
        }
    }

    fn build_skill(root: &str, entries: &[Entry]) -> Option<Skill> {
        let Some(manifest) = entries.iter().find(|e| e.path == SKILL_MD) else {
            tracing::error!("в файлах скилла нет SKILL.md: скилл не публикуется");
            return None;
        };
        let frontmatter = match parse_frontmatter(manifest.content) {
            Ok(f) => f,
            Err(e) => {
                tracing::error!(error = %e, "шапка SKILL.md не разобрана: скилл не публикуется");
                return None;
            }
        };
        let files = entries
            .iter()
            .map(|e| SkillResource::from_bytes(e.uri.clone(), e.content.as_bytes()))
            .collect();
        let skill = Skill::new(
            format!("{root}/{SKILL_MD}"),
            frontmatter,
            SkillResources::Files(files),
        );
        match skill.validate() {
            Ok(()) => Some(skill),
            Err(e) => {
                tracing::error!(error = %e, "запись скилла не прошла проверку: скилл не публикуется");
                None
            }
        }
    }

    fn build_dirs(root: &str, entries: &[Entry]) -> BTreeMap<String, Vec<Resource>> {
        // Каталоги: корень скилла и все родительские каталоги файлов.
        let mut dirs: BTreeSet<String> = BTreeSet::new();
        dirs.insert(String::new());
        for e in entries {
            let mut p = parent(e.path);
            while !p.is_empty() {
                dirs.insert(p.to_string());
                p = parent(p);
            }
        }
        let uri_of_dir = |d: &str| {
            if d.is_empty() {
                root.to_string()
            } else {
                format!("{root}/{}", encode_path(d))
            }
        };
        let mut out: BTreeMap<String, Vec<Resource>> = BTreeMap::new();
        for d in &dirs {
            let mut children: Vec<Resource> = dirs
                .iter()
                .filter(|c| !c.is_empty() && parent(c) == d.as_str())
                .map(|c| {
                    Resource::new(uri_of_dir(c), file_name(c)).with_mime_type(DIRECTORY_MIME_TYPE)
                })
                .collect();
            children.extend(
                entries
                    .iter()
                    .filter(|e| parent(e.path) == d.as_str())
                    .map(|e| {
                        Resource::new(e.uri.clone(), file_name(e.path))
                            .with_mime_type(e.mime)
                            .with_size(e.content.len() as u64)
                    }),
            );
            out.insert(uri_of_dir(d), children);
        }
        out
    }

    /// Запись скилла, если она собрана и прошла проверку.
    pub fn skill(&self) -> Option<&Skill> {
        self.skill.as_ref()
    }

    /// Все файлы скилла для `resources/list`; `SKILL.md` — с описанием из шапки.
    pub fn resources(&self) -> Vec<Resource> {
        let description = self
            .skill
            .as_ref()
            .map(|s| s.frontmatter.description.clone());
        self.entries
            .iter()
            .map(|e| {
                let r = Resource::new(e.uri.clone(), e.path)
                    .with_mime_type(e.mime)
                    .with_size(e.content.len() as u64);
                match (&description, e.path == SKILL_MD) {
                    (Some(d), true) if !d.is_empty() => r.with_description(d.clone()),
                    _ => r,
                }
            })
            .collect()
    }

    /// Текст файла для `resources/read`; `None` — такого ресурса нет.
    pub fn read(&self, uri: &str) -> Option<ReadResourceResult> {
        let e = self.entries.iter().find(|e| e.uri == uri)?;
        Some(ReadResourceResult::new(vec![
            ResourceContents::text(e.content, e.uri.clone()).with_mime_type(e.mime),
        ]))
    }

    /// Прямые потомки каталога для `resources/directory/read`; `None` — это не каталог.
    pub fn directory(&self, uri: &str) -> Option<Vec<Resource>> {
        let key = uri.strip_suffix('/').unwrap_or(uri);
        self.dirs.get(key).cloned()
    }
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(p, _)| p)
}

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, n)| n)
}

/// Кодирует путь для URI: латиница, цифры, `-._~/` как есть, остальное — `%XX`.
fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Тип файла по расширению; все файлы скилла — текст.
fn mime_type_of(path: &str) -> &'static str {
    let ext = file_name(path)
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("md" | "markdown") => MARKDOWN,
        Some("json") => "application/json",
        Some("yaml" | "yml") => "application/yaml",
        Some("csv") => "text/csv",
        Some("py") => "text/x-python",
        Some("sh") => "application/x-sh",
        _ => "text/plain",
    }
}

/// Разбирает шапку `SKILL.md`: блок между первой строкой `---` и следующей `---`.
///
/// Поддерживается подмножество YAML, которого хватает шапке скилла: строки
/// `ключ: значение`, значения в одинарных и двойных кавычках, блоки `>` и `|`
/// (с модификаторами `-`/`+`), простые многострочные значения, списки `- …`.
/// Поля кроме `name` и `description` попадают в `extra` строками или списками строк.
pub fn parse_frontmatter(text: &str) -> Result<SkillFrontmatter, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Err("SKILL.md не начинается с блока --- шапки".into());
    }
    let mut block: Vec<&str> = Vec::new();
    let mut closed = false;
    for line in lines {
        if line.trim_end() == "---" {
            closed = true;
            break;
        }
        block.push(line);
    }
    if !closed {
        return Err("у шапки SKILL.md нет закрывающей строки ---".into());
    }

    let mut fields: Vec<(String, Value)> = Vec::new();
    let mut i = 0;
    while i < block.len() {
        let line = block[i];
        i += 1;
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            // Продолжение без ключа (не должно встречаться) — пропускаем.
            continue;
        }
        let Some((key, rest)) = line.split_once(':') else {
            return Err(format!("строка шапки без «ключ: значение»: {line}"));
        };
        let key = key.trim().to_string();
        let rest = strip_comment(rest.trim());
        // Строки продолжения: с отступом или пустые.
        let mut cont: Vec<&str> = Vec::new();
        while i < block.len() {
            let l = block[i];
            if l.trim().is_empty() || l.starts_with([' ', '\t']) {
                cont.push(l);
                i += 1;
            } else {
                break;
            }
        }
        while cont.last().is_some_and(|l| l.trim().is_empty()) {
            cont.pop();
        }
        let value = if let Some(style) = rest.chars().next().filter(|c| *c == '>' || *c == '|') {
            Value::String(block_scalar(style, &rest[1..], &cont))
        } else if rest.is_empty() && cont.iter().any(|l| l.trim_start().starts_with("- ")) {
            Value::Array(
                cont.iter()
                    .filter_map(|l| l.trim_start().strip_prefix("- "))
                    .map(|v| Value::String(unquote(v.trim())))
                    .collect(),
            )
        } else if rest.starts_with('[') && rest.ends_with(']') {
            Value::Array(
                rest[1..rest.len() - 1]
                    .split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(|v| Value::String(unquote(v)))
                    .collect(),
            )
        } else {
            // Простое значение, возможно многострочное: строки склеиваются пробелом.
            let mut parts: Vec<&str> = Vec::new();
            if !rest.is_empty() {
                parts.push(rest);
            }
            parts.extend(cont.iter().map(|l| l.trim()).filter(|l| !l.is_empty()));
            let joined = parts.join(" ");
            Value::String(unquote(&joined))
        };
        fields.push((key, value));
    }

    let mut name = None;
    let mut description = None;
    let mut extra = JsonObject::new();
    for (k, v) in fields {
        match k.as_str() {
            "name" => name = v.as_str().map(str::to_string),
            "description" => description = v.as_str().map(str::to_string),
            _ => {
                extra.insert(k, v);
            }
        }
    }
    let name = name.ok_or("в шапке SKILL.md нет name")?;
    let description = description.ok_or("в шапке SKILL.md нет description")?;
    let mut fm = SkillFrontmatter::new(name, description);
    fm.extra = extra;
    Ok(fm)
}

/// Убирает комментарий ` #…` из значения без кавычек.
fn strip_comment(v: &str) -> &str {
    if v.starts_with(['"', '\'']) {
        return v;
    }
    match v.find(" #") {
        Some(i) => v[..i].trim_end(),
        None => v,
    }
}

/// Блок `>` (склейка строк пробелом, пустая строка — перевод строки) или `|`
/// (строки как есть). Модификатор `-` убирает завершающий перевод строки,
/// `+` и отсутствие модификатора оставляют один.
fn block_scalar(style: char, modifiers: &str, lines: &[&str]) -> String {
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let body: Vec<&str> = lines
        .iter()
        .map(|l| {
            if l.trim().is_empty() {
                ""
            } else {
                &l[indent.min(l.len())..]
            }
        })
        .collect();
    let mut out = String::new();
    if style == '|' {
        out = body.join("\n");
    } else {
        let mut first_in_paragraph = true;
        for l in body {
            if l.is_empty() {
                out.push('\n');
                first_in_paragraph = true;
            } else {
                if !first_in_paragraph {
                    out.push(' ');
                }
                out.push_str(l.trim_end());
                first_in_paragraph = false;
            }
        }
    }
    if !modifiers.trim_start().starts_with('-') && !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Снимает кавычки: `"…"` с экранированием `\"`, `\\`, `\n`, `\t`; `'…'` с `''`.
fn unquote(v: &str) -> String {
    let v = v.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let inner = &v[1..v.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(other) => out.push(other),
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    } else if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        v[1..v.len() - 1].replace("''", "'")
    } else {
        v.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::sha256_digest;

    #[test]
    fn server_skill_validates() {
        let set = skill_set();
        let skill = set.skill().expect("скилл собран");
        skill.validate().expect("запись скилла корректна");
        assert_eq!(skill.uri, "skill://sudact-stats/SKILL.md");
        assert_eq!(skill.uri, skill_uri());
        assert_eq!(skill.name(), SKILL_NAME);
        assert!(!skill.frontmatter.description.is_empty());
        let SkillResources::Files(files) = &skill.resources else {
            panic!("ожидался перечень файлов");
        };
        assert_eq!(files.len(), assets::skill_files().len());
        for (f, a) in files.iter().zip(assets::skill_files()) {
            assert_eq!(f.digest, sha256_digest(a.content.as_bytes()));
            assert_eq!(f.size, a.content.len() as u64);
            let read = set.read(&f.uri).expect("файл читается");
            let ResourceContents::TextResourceContents { text, .. } = &read.contents[0] else {
                panic!("ожидался текст");
            };
            f.verify(text.as_bytes()).expect("хэш и размер совпадают");
        }
        assert!(set.read("skill://sudact-stats/nope.md").is_none());
    }

    #[test]
    fn frontmatter_plain_quoted_and_blocks() {
        let fm = parse_frontmatter(
            "---\nname: sudact-stats\ndescription: \"Статистика: доли и \\\"медианы\\\"\"\nlicense: MIT # комментарий\n---\n# Тело\n",
        )
        .unwrap();
        assert_eq!(fm.name, "sudact-stats");
        assert_eq!(fm.description, "Статистика: доли и \"медианы\"");
        assert_eq!(fm.extra["license"], "MIT");

        let fm = parse_frontmatter(
            "---\nname: 'a-b'\ndescription: >-\n  Первая строка\n  вторая строка.\n\n  Новый абзац.\nallowed-tools:\n  - Read\n  - \"Grep\"\nnotes: |\n  строка 1\n  строка 2\nmulti: начало\n  продолжение\n---\n",
        )
        .unwrap();
        assert_eq!(fm.name, "a-b");
        assert_eq!(fm.description, "Первая строка вторая строка.\nНовый абзац.");
        assert_eq!(
            fm.extra["allowed-tools"],
            serde_json::json!(["Read", "Grep"])
        );
        assert_eq!(fm.extra["notes"], "строка 1\nстрока 2\n");
        assert_eq!(fm.extra["multi"], "начало продолжение");
    }

    #[test]
    fn frontmatter_errors() {
        assert!(parse_frontmatter("# без шапки").is_err());
        assert!(parse_frontmatter("---\nname: x\n").is_err());
        assert!(parse_frontmatter("---\ndescription: y\n---\n").is_err());
        assert!(parse_frontmatter("---\nname: x\ndescription: y\n---\n").is_ok());
    }

    #[test]
    fn directories() {
        let files = [
            SkillFile {
                path: "SKILL.md",
                content: "---\nname: demo\ndescription: d\n---\n",
            },
            SkillFile {
                path: "references/methodology.md",
                content: "# M\n",
            },
            SkillFile {
                path: "references/deep/x.txt",
                content: "x",
            },
        ];
        let set = SkillSet::build("demo", &files);
        set.skill().expect("скилл").validate().unwrap();
        let root = set.directory("skill://demo").unwrap();
        let names: Vec<_> = root.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["references", "SKILL.md"]);
        assert!(root[0].is_directory());
        let refs = set.directory("skill://demo/references/").unwrap();
        let names: Vec<_> = refs.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["deep", "methodology.md"]);
        assert_eq!(refs[1].size, Some(4));
        assert!(set.directory("skill://demo/SKILL.md").is_none());
        assert_eq!(set.resources().len(), 3);
        assert_eq!(set.resources()[0].description.as_deref(), Some("d"));
    }

    #[test]
    fn broken_skill_is_not_published() {
        let files = [SkillFile {
            path: "SKILL.md",
            content: "---\nname: other-name\ndescription: d\n---\n",
        }];
        let set = SkillSet::build("demo", &files);
        assert!(set.skill().is_none());
        assert_eq!(set.resources().len(), 1);
    }
}
