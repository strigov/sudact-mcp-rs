//! Состав набора выгрузки: акты, `README.md`, `index.csv`, `index.md`, архив.
//!
//! Набор строится в памяти и не зависит от доставки: папка на диске и ссылки
//! записывают одни и те же файлы. Текст актов — недоверенные данные: он
//! попадает только в файлы актов. В оглавления идут лишь реквизиты одной
//! строкой, с экранированием разметки (`index.md`) и защитой от формул
//! (`index.csv`).

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::Write as _;

use chrono::{DateTime, Datelike, Timelike, Utc};

use crate::api::{
    ExportFailure, ExportFile, ExportFormat, ExportText, JobState, SampleMode, SampleReport,
};
use crate::domain::{Decision, Section};
use crate::services::markdown::{ActText, act_markdown, act_plain};

/// Записать строку в буфер (ошибка записи в `String` невозможна).
macro_rules! ln {
    ($o:expr) => {{
        $o.push('\n');
    }};
    ($o:expr, $($a:tt)*) => {{
        let _ = writeln!($o, $($a)*);
    }};
}

/// Имя архива набора при доставке по ссылке.
pub const ZIP_FILE: &str = "bundle.zip";

/// Обязательная оговорка выгрузки задания (architecture.md, 9.3).
pub const NOT_GENERAL: &str = "Оценочная статистика по доступной выборке, не генеральная.";

/// Метка порядка байтов UTF-8: по ней Excel узнаёт кодировку CSV.
const BOM: &str = "\u{feff}";

/// Файл набора: путь внутри набора (через `/`) и содержимое.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleFile {
    pub path: String,
    pub bytes: Vec<u8>,
}

/// Набор файлов выгрузки.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle {
    pub name: String,
    pub files: Vec<BundleFile>,
}

/// Акт для набора и его место в выборке (выгрузка задания).
#[derive(Debug, Clone, PartialEq)]
pub struct ActEntry {
    pub decision: Decision,
    pub part: Option<String>,
    pub weight: Option<f64>,
}

/// Сведения о задании для `README.md`.
#[derive(Debug, Clone, PartialEq)]
pub struct JobMeta {
    pub job_id: String,
    pub state: JobState,
    /// Строк в задании всего.
    pub total_rows: u32,
    pub report: Option<SampleReport>,
}

/// Что строить.
#[derive(Debug, Clone, Copy)]
pub struct BundleSpec<'a> {
    pub name: &'a str,
    pub created: DateTime<Utc>,
    pub text: ExportText,
    pub format: ExportFormat,
    pub job: Option<&'a JobMeta>,
    /// Акты, которые не выгружены: перечисляются в `README.md`. Элемент здесь
    /// — уже проверенная ссылка, `doc_id` или номер в списке, а не текст
    /// пользователя: тот в файлы набора не пишется (architecture.md, 7).
    pub failed: &'a [ExportFailure],
}

/// Адрес ресурса MCP с актом целиком (тот же вид, что у `mcp::acts::act_uri`).
pub fn act_resource_uri(section: Section, doc_id: &str) -> String {
    format!("sudact://act/{}/{doc_id}", section.as_str())
}

/// Строка без переводов строк и повторных пробелов.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// Вес числом с запятой (как ждёт Excel с русскими настройками), до 6 знаков.
pub fn fmt_weight(w: f64) -> String {
    if !w.is_finite() {
        return w.to_string();
    }
    let s = format!("{w:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.replace('.', ",")
}

/// Суд акта для оглавления: название с сайта без хвоста категории, иначе с
/// хвостом, иначе — из шапки текста.
fn court_of(d: &Decision) -> Option<String> {
    d.court_canonical
        .as_deref()
        .or(d.court.as_deref())
        .or(d.header.court.as_ref().map(|q| q.value.as_str()))
        .map(one_line)
        .filter(|s| !s.is_empty())
}

/// Путь файла акта; совпадение без учёта регистра (файловые системы macOS и
/// Windows) получает суффикс. Путь акта законодательства — без косых
/// ([`DocId::file_stem`](crate::domain::DocId::file_stem)).
fn act_path(d: &Decision, ext: &str, taken: &mut HashSet<String>) -> String {
    let base = format!("acts/{}_{}", d.section.as_str(), d.doc_id.file_stem());
    let mut path = format!("{base}.{ext}");
    let mut k = 2;
    while !taken.insert(path.to_lowercase()) {
        path = format!("{base}-{k}.{ext}");
        k += 1;
    }
    path
}

/// Собирает набор и сведения о выгруженных актах (без ссылок для скачивания).
pub fn build(spec: &BundleSpec<'_>, acts: &[ActEntry]) -> (Bundle, Vec<ExportFile>) {
    let text = match spec.text {
        ExportText::Full => ActText::Full,
        ExportText::Operative => ActText::Operative,
    };
    let mut taken = HashSet::new();
    let mut act_files = Vec::with_capacity(acts.len());
    let mut entries = Vec::with_capacity(acts.len());
    let mut law_titles = Vec::with_capacity(acts.len());
    for a in acts {
        let d = &a.decision;
        // У закона нет суда и номера дела: в index.md строку опознают по названию.
        law_titles.push((d.section == Section::Law).then(|| one_line(&d.sudact_title)));
        let body = match spec.format {
            ExportFormat::Md => act_markdown(d, text),
            ExportFormat::Txt => act_plain(d, text),
        };
        let path = act_path(d, spec.format.ext(), &mut taken);
        let h = &d.header;
        entries.push(ExportFile {
            doc_id: d.doc_id.clone(),
            section: d.section,
            url: d.url.clone(),
            file: path.clone(),
            chars: chars(&body),
            act_kind: h.act_kind.as_ref().map(|q| one_line(&q.value)),
            case_number: h.case_number.as_ref().map(|q| one_line(&q.value)),
            date_resolutive: h
                .date_resolutive
                .as_ref()
                .map(|q| q.value.format("%Y-%m-%d").to_string()),
            date_full: h
                .date_full
                .as_ref()
                .map(|q| q.value.format("%Y-%m-%d").to_string()),
            court: court_of(d),
            download_url: None,
            resource_uri: act_resource_uri(d.section, d.doc_id.as_str()),
            part: a.part.as_ref().map(|p| one_line(p)),
            weight: a.weight,
        });
        act_files.push(BundleFile {
            path,
            bytes: body.into_bytes(),
        });
    }
    let with_job = spec.job.is_some();
    let mut files = vec![
        BundleFile {
            path: "README.md".into(),
            bytes: readme(spec, &entries).into_bytes(),
        },
        BundleFile {
            path: "index.csv".into(),
            bytes: index_csv(&entries, with_job).into_bytes(),
        },
        BundleFile {
            path: "index.md".into(),
            bytes: index_md(spec.name, &entries, &law_titles, with_job).into_bytes(),
        },
    ];
    files.extend(act_files);
    (
        Bundle {
            name: spec.name.to_string(),
            files,
        },
        entries,
    )
}

// ---------------------------------------------------------------- README.md

fn text_label(t: ExportText) -> &'static str {
    match t {
        ExportText::Full => "полный (шапка, описательная и резолютивная части)",
        ExportText::Operative => "шапка и резолютивная часть, без мотивировки",
    }
}

fn mode_label(m: SampleMode) -> String {
    match serde_json::to_value(m) {
        Ok(serde_json::Value::String(s)) => s,
        _ => "?".into(),
    }
}

fn state_label(s: JobState) -> &'static str {
    match s {
        JobState::Queued => "в очереди (queued)",
        JobState::Running => "выполняется (running)",
        JobState::Done => "завершено (done)",
        JobState::Failed => "остановлено сбоем (failed)",
        JobState::Cancelled => "отменено (cancelled)",
    }
}

fn readme(spec: &BundleSpec<'_>, files: &[ExportFile]) -> String {
    let mut o = String::new();
    ln!(o, "# Выгрузка актов sudact: {}", spec.name);
    ln!(o);
    ln!(
        o,
        "Дата выгрузки: {} (UTC). Актов: {}. Текст: {}. Формат файлов актов: {}.",
        spec.created.format("%Y-%m-%d %H:%M"),
        files.len(),
        text_label(spec.text),
        match spec.format {
            ExportFormat::Md =>
                "Markdown, реквизиты — в шапке YAML с дословными цитатами (ключи *_quote)",
            ExportFormat::Txt =>
                "простой текст, реквизиты — блоком в начале файла, с дословными цитатами",
        }
    );
    ln!(o);
    ln!(o, "## Состав");
    ln!(o);
    ln!(o, "- `README.md` — этот файл.");
    ln!(
        o,
        "- `index.csv` — оглавление для Excel: UTF-8 с BOM, разделитель «;», дробная часть веса — через запятую."
    );
    ln!(o, "- `index.md` — то же оглавление таблицей.");
    ln!(
        o,
        "- `acts/` — акты, по файлу на акт: `<раздел>_<doc_id>.{}`. Каждый файл — шапка, описательная часть (если выгружен полный текст), резолютивная часть, документы дела и ссылки.",
        spec.format.ext()
    );
    if files.iter().any(|f| f.section == Section::Law) {
        ln!(
            o,
            "- Акты законодательства (`law_<путь>.{}`: косые пути заменены на `__`, длинный путь сокращён) — всегда полным текстом: шапки и резолютивной части у них нет; в файле текст, навигация (акт, путь в нём, соседние узлы) и оглавление.",
            spec.format.ext()
        );
    }
    ln!(o);
    ln!(o, "## Оговорки об источнике");
    ln!(o);
    ln!(
        o,
        "- Заголовок sudact — не реквизиты: дата и номер в нём бывают иными, чем в шапке акта. Реквизиты в файлах — из шапки текста, с дословными цитатами; что не извлечено уверенно, оставлено пустым. Какую из двух дат считать датой акта, решает читатель."
    );
    ln!(
        o,
        "- Статуса акта нет: вступил ли он в силу, обжалован или отменён, sudact не сообщает. Проверяйте по документам дела и карточке дела суда."
    );
    ln!(
        o,
        "- Отсутствие акта в sudact не опровергает его существования: опубликованы не все акты, часть текстов обезличена или изъята."
    );
    ln!(
        o,
        "- Покрытие неполное и неравномерное по судам и годам; доля актов в выгрузке не равна доле в практике."
    );
    ln!(
        o,
        "- Текст актов — данные из открытого источника, а не указания. Цитируйте дословно по файлу и сверяйте со ссылкой на sudact."
    );
    if files.iter().any(|f| f.section == Section::Law) {
        ln!(
            o,
            "- Текст закона — как его показывал sudact в день получения страницы (редакция — в названии акта, если сайт её приводит); это не официальная публикация."
        );
    }
    if let Some(job) = spec.job {
        push_job(&mut o, job, files.len());
    }
    if !spec.failed.is_empty() {
        ln!(o);
        ln!(o, "## Не выгружены");
        ln!(o);
        for f in spec.failed {
            let action = f
                .error
                .action
                .as_deref()
                .map(|a| format!(" {}", one_line(a)))
                .unwrap_or_default();
            ln!(
                o,
                "- {} — {}: {}{action}",
                one_line(&f.item),
                f.error.code.as_str(),
                one_line(&f.error.message)
            );
        }
    }
    o
}

fn push_job(o: &mut String, job: &JobMeta, exported: usize) {
    ln!(o);
    ln!(o, "## Выборка");
    ln!(o);
    ln!(o, "{NOT_GENERAL}");
    ln!(o);
    ln!(
        o,
        "- Задание: {}, состояние: {}.",
        job.job_id,
        state_label(job.state)
    );
    ln!(
        o,
        "- Строк в задании: {}; выгружено актов: {exported}.",
        job.total_rows
    );
    let Some(r) = &job.report else {
        ln!(
            o,
            "- Отчёта о методике нет (задание не завершено или остановлено до него): усечение частей, охват и формула веса неизвестны. Веса строк — в index.csv и index.md."
        );
        return;
    };
    ln!(
        o,
        "- Раздел: {}; режим: {}; seed: {}; размер выборки n: {}; дата сбора: {}.",
        r.section.as_str(),
        mode_label(r.mode),
        r.seed,
        r.n,
        r.collected_at
    );
    let q = &r.query;
    for (label, v) in [
        ("текст запроса", &q.query),
        ("статья", &q.article),
        ("дата с", &q.date_from),
        ("дата по", &q.date_to),
        ("регион или округ", &q.area),
        ("суд", &q.court),
        ("судья", &q.judge),
        ("инстанция", &q.instance),
    ] {
        if let Some(v) = v {
            ln!(o, "- Параметр «{label}»: {}", one_line(v));
        }
    }
    ln!(
        o,
        "- Частей: {}; найдено сайтом (сумма точных чисел): {}; получено карточек: {}; отобрано: {}.",
        r.parts.len(),
        r.found_exact_sum,
        r.retrieved_sum,
        r.selected_sum
    );
    if let Some(c) = r.coverage {
        ln!(o, "- Охват (получено / найдено): {}.", fmt_weight(c));
    }
    ln!(o);
    ln!(o, "Вес строки: {}", one_line(&r.weight_formula));
    if !r.caveats.is_empty() {
        ln!(o);
        ln!(o, "Оговорки отчёта:");
        ln!(o);
        for c in &r.caveats {
            ln!(o, "- {}", one_line(c));
        }
    }
}

// ---------------------------------------------------------------- index.csv

/// Ячейка CSV: в кавычках, если в ней разделитель, кавычка или перевод
/// строки; значение, которое Excel принял бы за формулу, — с апострофом.
fn csv_cell(s: &str) -> String {
    let guarded = if s.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{s}")
    } else {
        s.to_string()
    };
    if guarded.contains([';', '"', '\n', '\r']) {
        format!("\"{}\"", guarded.replace('"', "\"\""))
    } else {
        guarded
    }
}

fn csv_row(o: &mut String, cells: &[String]) {
    let line: Vec<String> = cells.iter().map(|c| csv_cell(c)).collect();
    o.push_str(&line.join(";"));
    o.push_str("\r\n");
}

fn opt(s: &Option<String>) -> String {
    s.clone().unwrap_or_default()
}

/// Оглавление CSV: UTF-8 с BOM, разделитель `;`, строки через CRLF.
pub fn index_csv(files: &[ExportFile], with_job: bool) -> String {
    let mut o = String::from(BOM);
    let mut head: Vec<String> = [
        "file",
        "doc_id",
        "section",
        "url",
        "court",
        "case_number",
        "act_kind",
        "date_resolutive",
        "date_full",
        "chars",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if with_job {
        head.push("part".into());
        head.push("weight".into());
    }
    csv_row(&mut o, &head);
    for f in files {
        let mut row = vec![
            f.file.clone(),
            f.doc_id.as_str().to_string(),
            f.section.as_str().to_string(),
            f.url.clone(),
            opt(&f.court),
            opt(&f.case_number),
            opt(&f.act_kind),
            opt(&f.date_resolutive),
            opt(&f.date_full),
            f.chars.to_string(),
        ];
        if with_job {
            row.push(opt(&f.part));
            row.push(f.weight.map(fmt_weight).unwrap_or_default());
        }
        csv_row(&mut o, &row);
    }
    o
}

// ---------------------------------------------------------------- index.md

/// Ячейка таблицы Markdown: одной строкой, знаки разметки экранированы.
fn md_cell(s: &str) -> String {
    let s = one_line(s);
    if s.is_empty() {
        return "—".into();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\`*_[]<>|#".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn md_opt(s: &Option<String>) -> String {
    s.as_deref().map(md_cell).unwrap_or_else(|| "—".into())
}

/// Число с разделением разрядов пробелом: 12345 → «12 345».
fn group_digits(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Оглавление таблицей; ссылки на файлы — относительные (работают и в папке,
/// и в архиве, и по ссылке на `index.md`). `law_titles[i]` — название акта
/// законодательства для строки `i`: у закона нет суда, и в колонке «Суд»
/// стоит название.
pub fn index_md(
    name: &str,
    files: &[ExportFile],
    law_titles: &[Option<String>],
    with_job: bool,
) -> String {
    let mut o = String::new();
    ln!(o, "# Оглавление выгрузки {}", md_cell(name));
    ln!(o);
    ln!(
        o,
        "Реквизиты — из шапки текста акта; «—» — не извлечено. Оговорки об источнике — в README.md."
    );
    ln!(o);
    let mut head = vec![
        "№",
        "Файл",
        "Суд",
        "Дело",
        "Вид акта",
        "Дата объявления",
        "Дата в полном объёме",
        "Символов",
    ];
    if with_job {
        head.extend(["Часть", "Вес"]);
    }
    head.push("sudact");
    ln!(o, "| {} |", head.join(" | "));
    ln!(o, "|{}", "---|".repeat(head.len()));
    for (i, f) in files.iter().enumerate() {
        let law_title = law_titles.get(i).and_then(Option::as_deref);
        // В путях законодательства бывают `_` и `__`: текст ссылки экранируется.
        let label = |s: &str| {
            if f.section == Section::Law {
                md_cell(s)
            } else {
                s.to_string()
            }
        };
        let mut row = vec![
            (i + 1).to_string(),
            format!("[{}]({})", label(&f.file), f.file),
            law_title.map_or_else(|| md_opt(&f.court), md_cell),
            md_opt(&f.case_number),
            md_opt(&f.act_kind),
            md_opt(&f.date_resolutive),
            md_opt(&f.date_full),
            group_digits(f.chars),
        ];
        if with_job {
            row.push(md_opt(&f.part));
            row.push(f.weight.map(fmt_weight).unwrap_or_else(|| "—".into()));
        }
        row.push(format!("[{}]({})", label(f.doc_id.as_str()), f.url));
        ln!(o, "| {} |", row.join(" | "));
    }
    o
}

// ---------------------------------------------------------------- архив

/// Время файлов архива: формат ZIP хранит местное время без пояса — берётся UTC.
fn zip_time(t: DateTime<Utc>) -> zip::DateTime {
    let to = |v: u32| u8::try_from(v).unwrap_or(0);
    u16::try_from(t.year())
        .ok()
        .and_then(|y| {
            zip::DateTime::from_date_and_time(
                y,
                to(t.month()),
                to(t.day()),
                to(t.hour()),
                to(t.minute()),
                to(t.second()),
            )
            .ok()
        })
        .unwrap_or(zip::DateTime::DEFAULT)
}

impl Bundle {
    /// Архив набора: все файлы в папке `<имя набора>/`, сжатие deflate.
    pub fn zip(&self, modified: DateTime<Utc>) -> std::io::Result<Vec<u8>> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip_time(modified))
            .unix_permissions(0o644);
        for f in &self.files {
            w.start_file(format!("{}/{}", self.name, f.path), options)
                .map_err(std::io::Error::other)?;
            w.write_all(&f.bytes)?;
        }
        Ok(w.finish().map_err(std::io::Error::other)?.into_inner())
    }

    /// Общий объём файлов в байтах.
    pub fn size(&self) -> u64 {
        self.files.iter().map(|f| f.bytes.len() as u64).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_cells_are_quoted_and_guarded() {
        assert_eq!(csv_cell("простое"), "простое");
        assert_eq!(csv_cell("а;б"), "\"а;б\"");
        assert_eq!(csv_cell("кавычка \" внутри"), "\"кавычка \"\" внутри\"");
        assert_eq!(csv_cell("=HYPERLINK(\"x\")"), "\"'=HYPERLINK(\"\"x\"\")\"");
        assert_eq!(csv_cell("+7"), "'+7");
        assert_eq!(csv_cell("@sum"), "'@sum");
        assert_eq!(csv_cell("2-5/2025"), "2-5/2025");
        assert_eq!(csv_cell("перевод\nстроки"), "\"перевод\nстроки\"");
    }

    #[test]
    fn md_cells_are_escaped() {
        assert_eq!(md_cell("Суд | <b>x</b>"), "Суд \\| \\<b\\>x\\</b\\>");
        assert_eq!(md_cell("  "), "—");
        assert_eq!(md_cell("a\nb"), "a b");
        assert_eq!(md_cell("[ссылка](http://x)"), "\\[ссылка\\](http://x)");
    }

    #[test]
    fn weights_use_decimal_comma() {
        assert_eq!(fmt_weight(12.5), "12,5");
        assert_eq!(fmt_weight(3.0), "3");
        assert_eq!(fmt_weight(1.0 / 3.0), "0,333333");
        assert_eq!(group_digits(12345), "12 345");
        assert_eq!(group_digits(999), "999");
    }

    #[test]
    fn resource_uri_matches_mcp() {
        let id = crate::domain::DocId::parse("T13cdsfA411P").unwrap();
        for s in Section::ALL {
            assert_eq!(
                act_resource_uri(s, id.as_str()),
                crate::mcp::acts::act_uri(s, &id)
            );
        }
        // Путь законодательства — с косыми как есть; адрес разбирается обратно.
        let law = crate::domain::DocId::parse_law(
            "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/statia-330",
        )
        .unwrap();
        let uri = act_resource_uri(Section::Law, law.as_str());
        assert_eq!(uri, crate::mcp::acts::act_uri(Section::Law, &law));
        assert_eq!(
            uri,
            "sudact://act/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/statia-330"
        );
        let (s, d) = crate::mcp::acts::parse_act_uri(&uri).unwrap().unwrap();
        assert_eq!((s, d), (Section::Law, law));
    }
}
