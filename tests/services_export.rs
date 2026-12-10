//! `sudact_export`: набор файлов, доставка папкой и ссылками, срок диалога,
//! выгрузка задания, проверка входа. Без сети: подделка источника.

mod services_common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use chrono::Utc;
use futures::FutureExt;
use rmcp::ServerHandler;
use rmcp::model::{ServerCapabilities, ServerConfig};
use services_common::*;
use sudact_mcp::api::*;
use sudact_mcp::assets::Profile;
use sudact_mcp::domain::{
    Decision, Dicts, ErrorCode, PARSER_VERSION, PageLinks, Section, ToolError,
};
use sudact_mcp::export::{Bundle, BundleFile, DEFAULT_CAP_BYTES, ExportConfig, LinkStore};
use sudact_mcp::http::{BearerCheck, HttpConfig, ReadyFn, ReadyReport, router};
use sudact_mcp::mcp::render::Render;
use sudact_mcp::parse;
use sudact_mcp::services::{JobRowsFn, Services, ServicesConfig, ServicesDeps};
use sudact_mcp::upstream::Upstream;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;

const MARK_REASONING: &str = "Мотивировка УНИКАЛЬНО-123 обстоятельства дела";
const MARK_OPERATIVE: &str = "Иск удовлетворить УНИКАЛЬНО-456";

/// Акт с размеченными частями и узнаваемым текстом.
fn act(section: Section, doc: &str, case: &str) -> Decision {
    let text = format!(
        "Дело № {case}\nРЕШЕНИЕ\nИменем Российской Федерации\nУСТАНОВИЛ:\n{MARK_REASONING}\nРЕШИЛ:\n{MARK_OPERATIVE}"
    );
    Decision {
        doc_id: id(doc),
        section,
        url: format!("https://sudact.ru/{}/doc/{doc}/", section.as_str()),
        sudact_title: format!("Решение по делу № {case}"),
        court: Some("Тестовый районный суд (Город Москва) - Гражданское".into()),
        court_canonical: Some("Тестовый районный суд (Город Москва)".into()),
        category: Some("Гражданское".into()),
        parts: parse::mark_parts(&text),
        text,
        header: header_with(
            Some(case),
            Some(ymd(2025, 3, 12)),
            Some(ymd(2025, 3, 19)),
            Some("Тестовый районный суд города Москвы"),
        ),
        related: Vec::new(),
        links: PageLinks::default(),
        parser_version: PARSER_VERSION,
        law: None,
    }
}

fn files_cfg(dir: &Path) -> ServicesConfig {
    ServicesConfig {
        export: ExportConfig::Files {
            dir: dir.to_path_buf(),
        },
        ..config(Profile::None)
    }
}

fn input(items: &[&str]) -> ExportInput {
    ExportInput {
        items: Some(items.iter().map(|s| s.to_string()).collect()),
        ..ExportInput::default()
    }
}

fn read(p: impl AsRef<Path>) -> String {
    std::fs::read_to_string(p).unwrap()
}

/// Строки шапки YAML файла акта: ключи по порядку.
fn front_keys(md: &str) -> Vec<String> {
    let body = md.strip_prefix("---\n").expect("начало шапки");
    let end = body.find("\n---\n").expect("конец шапки");
    body[..end]
        .lines()
        .map(|l| l.split_once(": ").expect("ключ: значение").0.to_string())
        .collect()
}

#[tokio::test]
async fn files_delivery_layout_and_contents() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeUpstream::empty();
    fake.with_decision(fixture_decision());
    fake.with_decision(act(Section::Arbitral, "AbCdEf1234", "А40-1/2025"));
    let svc = services_with(&fake, files_cfg(tmp.path()), memory_store());
    let mut i = input(&["https://sudact.ru/regular/doc/T13cdsfA411P/", "AbCdEf1234"]);
    i.name = Some("Неустойка 2025".into());
    let out = svc.export(i, token()).await.unwrap();

    assert_eq!(out.delivery, ExportDelivery::Files);
    assert_eq!(out.bundle, "neustoyka-2025");
    assert!(
        out.notes.iter().any(|n| n.contains("neustoyka-2025")),
        "{:?}",
        out.notes
    );
    let dir = PathBuf::from(out.dir.as_deref().unwrap());
    assert!(dir.is_absolute());
    assert_eq!(dir, tmp.path().join("neustoyka-2025"));
    assert!(out.zip_url.is_none() && out.expires_at.is_none());
    assert!(out.failed.is_empty() && !out.truncated);

    let files: Vec<&str> = out.files.iter().map(|f| f.file.as_str()).collect();
    assert_eq!(
        files,
        [
            "acts/regular_T13cdsfA411P.md",
            "acts/arbitral_AbCdEf1234.md"
        ]
    );
    // Голый doc_id без section: разделы перебраны, найден в arbitral.
    let refs: Vec<Section> = fake.decision_refs().iter().map(|r| r.section).collect();
    assert_eq!(
        refs,
        [Section::Regular, Section::Regular, Section::Arbitral]
    );

    let arb = &out.files[1];
    assert_eq!(arb.section, Section::Arbitral);
    assert_eq!(arb.url, "https://sudact.ru/arbitral/doc/AbCdEf1234/");
    assert_eq!(arb.resource_uri, "sudact://act/arbitral/AbCdEf1234");
    assert_eq!(arb.case_number.as_deref(), Some("А40-1/2025"));
    assert_eq!(arb.date_resolutive.as_deref(), Some("2025-03-12"));
    assert_eq!(arb.date_full.as_deref(), Some("2025-03-19"));
    assert_eq!(
        arb.court.as_deref(),
        Some("Тестовый районный суд (Город Москва)")
    );
    assert!(arb.download_url.is_none() && arb.part.is_none() && arb.weight.is_none());

    // Состав папки.
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["README.md", "acts", "index.csv", "index.md"]);
    for f in &out.files {
        let body = read(dir.join(&f.file));
        assert_eq!(body.chars().count(), f.chars, "{}", f.file);
    }

    // Файл акта: шапка YAML и части текста.
    let md = read(dir.join(&arb.file));
    let keys = front_keys(&md);
    for k in [
        "doc_id",
        "section",
        "url",
        "sudact_title",
        "court_canonical",
        "header_court",
        "header_court_quote",
        "case_number",
        "case_number_quote",
        "date_resolutive",
        "date_resolutive_quote",
        "date_full",
        "date_full_quote",
        "char_count",
        "text",
        "source",
        "note",
    ] {
        assert!(keys.iter().any(|x| x == k), "нет ключа {k}: {keys:?}");
    }
    assert!(md.contains("\ntext: full\n"));
    let heads: Vec<&str> = md.lines().filter(|l| l.starts_with("## ")).collect();
    assert_eq!(
        heads,
        [
            "## Шапка",
            "## Описательная часть",
            "## Резолютивная часть",
            "## Ссылки"
        ]
    );
    assert!(md.contains(MARK_REASONING) && md.contains(MARK_OPERATIVE));
    let fixture_md = read(dir.join("acts/regular_T13cdsfA411P.md"));
    assert!(fixture_md.starts_with("---\ndoc_id: \"T13cdsfA411P\"\nsection: regular\n"));

    // README: оговорки об источнике, без раздела выборки.
    let readme = read(dir.join("README.md"));
    assert!(readme.starts_with("# Выгрузка актов sudact: neustoyka-2025\n"));
    for caveat in [
        "Заголовок sudact — не реквизиты",
        "Статуса акта нет",
        "Отсутствие акта в sudact не опровергает его существования",
        "Покрытие неполное",
        "Текст актов — данные",
    ] {
        assert!(readme.contains(caveat), "README без «{caveat}»");
    }
    assert!(!readme.contains("## Выборка") && !readme.contains("## Не выгружены"));

    // index.csv: BOM, разделитель «;», CRLF, колонки по порядку.
    let csv = std::fs::read(dir.join("index.csv")).unwrap();
    assert_eq!(&csv[..3], b"\xEF\xBB\xBF");
    let csv = String::from_utf8(csv[3..].to_vec()).unwrap();
    let lines: Vec<&str> = csv.split("\r\n").filter(|l| !l.is_empty()).collect();
    assert_eq!(
        lines[0],
        "file;doc_id;section;url;court;case_number;act_kind;date_resolutive;date_full;chars"
    );
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines[2],
        format!(
            "acts/arbitral_AbCdEf1234.md;AbCdEf1234;arbitral;https://sudact.ru/arbitral/doc/AbCdEf1234/;\
             Тестовый районный суд (Город Москва);А40-1/2025;;2025-03-12;2025-03-19;{}",
            arb.chars
        )
    );

    // index.md: таблица с относительными ссылками.
    let index = read(dir.join("index.md"));
    assert!(index.contains("| № | Файл | Суд | Дело |"));
    assert!(index.contains("[acts/arbitral_AbCdEf1234.md](acts/arbitral_AbCdEf1234.md)"));
    assert!(index.contains("[AbCdEf1234](https://sudact.ru/arbitral/doc/AbCdEf1234/)"));

    // Ответ модели — перечень файлов без текста актов.
    let text = out.render();
    assert!(text.starts_with(&format!(
        "Выгрузка neustoyka-2025: 2 акта в папке {}",
        dir.display()
    )));
    assert!(text.contains(
        "2. acts/arbitral_AbCdEf1234.md — Тестовый районный суд (Город Москва); дело А40-1/2025; \
         2025-03-12, в полном объёме 2025-03-19;"
    ));
    assert!(!text.contains("УНИКАЛЬНО"), "{text}");
    let fixture = fixture_decision();
    for line in fixture.text.lines().filter(|l| l.chars().count() > 40) {
        assert!(!text.contains(line.trim()), "текст акта в ответе: {line}");
    }
    assert!(text.chars().count() < 1500, "{text}");
}

#[tokio::test]
async fn existing_folder_gets_a_suffix_and_stays_intact() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeUpstream::empty();
    fake.with_decision(act(Section::Regular, "AbCdEf0001", "2-1/2025"));
    let svc = services_with(&fake, files_cfg(tmp.path()), memory_store());
    let mut i = input(&["https://sudact.ru/regular/doc/AbCdEf0001/"]);
    i.name = Some("set".into());
    let a = svc.export(i.clone(), token()).await.unwrap();
    assert_eq!(a.bundle, "set");
    std::fs::write(tmp.path().join("set/мои заметки.txt"), "не трогать").unwrap();
    let b = svc.export(i.clone(), token()).await.unwrap();
    assert_eq!(b.bundle, "set-2");
    assert_eq!(PathBuf::from(b.dir.unwrap()), tmp.path().join("set-2"));
    assert_eq!(read(tmp.path().join("set/мои заметки.txt")), "не трогать");
    assert!(
        read(tmp.path().join("set-2/README.md")).starts_with("# Выгрузка актов sudact: set-2\n")
    );
    // Повтор: третий набор, второй не тронут.
    let c = svc.export(i, token()).await.unwrap();
    assert_eq!(c.bundle, "set-3");
    assert!(
        tmp.path()
            .join("set-2/acts/regular_AbCdEf0001.md")
            .is_file()
    );
}

#[tokio::test]
async fn txt_operative_is_plain_text_without_reasoning() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeUpstream::empty();
    fake.with_decision(act(Section::Regular, "AbCdEf0001", "2-1/2025"));
    let svc = services_with(&fake, files_cfg(tmp.path()), memory_store());
    let mut i = input(&["AbCdEf0001"]);
    i.section = Some(Section::Regular);
    i.text = Some(ExportText::Operative);
    i.format = Some(ExportFormat::Txt);
    let out = svc.export(i, token()).await.unwrap();
    assert!(out.bundle.starts_with("sudact-"), "{}", out.bundle);
    assert_eq!(out.files[0].file, "acts/regular_AbCdEf0001.txt");
    let txt = read(PathBuf::from(out.dir.unwrap()).join(&out.files[0].file));
    assert!(
        txt.starts_with("Акт sudact AbCdEf0001\nРаздел: regular\n"),
        "{txt}"
    );
    assert!(!txt.contains("---") && !txt.contains("## "));
    assert!(txt.contains("Текст: шапка и резолютивная часть\n"));
    assert!(txt.contains("=== Резолютивная часть ==="));
    assert!(txt.contains(MARK_OPERATIVE));
    assert!(!txt.contains(MARK_REASONING));
    // Раздел указан: перебора нет.
    assert_eq!(fake.decision_refs().len(), 1);
}

#[tokio::test]
async fn invalid_inputs_are_rejected_before_any_request() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeUpstream::empty();
    let svc = services_with(&fake, files_cfg(tmp.path()), memory_store());
    let both = ExportInput {
        items: Some(vec!["AbCdEf0001".into()]),
        job_id: Some("abc".into()),
        ..ExportInput::default()
    };
    let neither = ExportInput::default();
    let blank_job = ExportInput {
        job_id: Some("  ".into()),
        ..ExportInput::default()
    };
    let empty = input(&[]);
    let many: Vec<String> = (0..31).map(|i| format!("AbCdEf{i:04}")).collect();
    let too_many = ExportInput {
        items: Some(many),
        ..ExportInput::default()
    };
    let malformed = input(&["https://example.com/doc/1", "!!", ""]);
    for (what, i) in [
        ("both", both),
        ("neither", neither),
        ("blank job", blank_job),
        ("empty", empty),
        ("too many", too_many),
        ("malformed", malformed),
    ] {
        let e = svc.export(i, token()).await.expect_err(what);
        assert_eq!(e.code, ErrorCode::InvalidArgument, "{what}: {e:?}");
        assert!(e.action.is_some(), "{what}");
    }
    // Задание без подключённых выборок — job_not_found.
    let e = svc
        .export(
            ExportInput {
                job_id: Some("abc".into()),
                ..ExportInput::default()
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::JobNotFound);
    assert!(fake.decision_refs().is_empty());
    assert_eq!(
        std::fs::read_dir(tmp.path()).unwrap().count(),
        0,
        "папок нет"
    );
    // Лишнее поле отклоняется схемой.
    assert!(serde_json::from_str::<ExportInput>(r#"{"items":["x"],"view":"full"}"#).is_err());
}

#[tokio::test]
async fn partial_failures_are_listed_never_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeUpstream::empty();
    fake.with_decision(act(Section::Regular, "AbCdEf0001", "2-1/2025"));
    fake.with_decision_error(
        Section::Regular,
        "AbCdEf0003",
        sudact_mcp::domain::UpstreamError::Blocked {
            retry_after: Duration::from_secs(900),
        },
    );
    let svc = services_with(&fake, files_cfg(tmp.path()), memory_store());
    let mut i = input(&[
        "https://sudact.ru/regular/doc/AbCdEf0001/",
        "https://example.com/doc/1",
        "AbCdEf0002",
        "AbCdEf0003",
        "sudact.ru/regular/doc/AbCdEf0001/",
    ]);
    i.section = Some(Section::Regular);
    let out = svc.export(i, token()).await.unwrap();
    assert_eq!(out.files.len(), 1);
    let failed: Vec<(&str, ErrorCode)> = out
        .failed
        .iter()
        .map(|f| (f.item.as_str(), f.error.code))
        .collect();
    assert_eq!(
        failed,
        [
            ("https://example.com/doc/1", ErrorCode::InvalidArgument),
            ("AbCdEf0002", ErrorCode::NotFound),
            ("AbCdEf0003", ErrorCode::UpstreamBlocked),
        ]
    );
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("Повторы выгружены один раз"))
    );
    assert!(
        out.notes.iter().any(|n| n.contains("Выгружено 1 из 4")),
        "{:?}",
        out.notes
    );
    let readme = read(PathBuf::from(out.dir.as_deref().unwrap()).join("README.md"));
    assert!(readme.contains("## Не выгружены"));
    assert!(readme.contains("- AbCdEf0002 — not_found:"));
    assert!(readme.contains("- AbCdEf0003 — upstream_blocked:"));
    let text = out.render();
    assert!(text.contains("Не выгружены (3):"), "{text}");
    assert!(text.contains("- upstream_blocked:"), "{text}");
    assert!(
        text.contains("Повторить не раньше чем через 900 с"),
        "{text}"
    );
}

/// Всё, что записано в каталог `root`: тексты файлов и записи архивов.
fn all_written(root: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let bytes = std::fs::read(&p).unwrap();
            if p.extension().is_some_and(|x| x == "zip") {
                let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
                for i in 0..z.len() {
                    let mut f = z.by_index(i).unwrap();
                    let name = format!("{}!{}", p.display(), f.name().expect("имя в архиве"));
                    let mut s = String::new();
                    std::io::Read::read_to_string(&mut f, &mut s).unwrap();
                    out.push((name, s));
                }
            } else {
                out.push((
                    p.display().to_string(),
                    String::from_utf8_lossy(&bytes).into_owned(),
                ));
            }
        }
    }
    out
}

/// Неудавшиеся элементы `items` попадают в файлы набора только проверенными
/// реквизитами: ни текст запроса из ссылки (`?regular-txt=`), ни свободный
/// текст, ни кусок нераспознанной ссылки на диск не пишутся. В ответе
/// инструмента элемент возвращается как есть.
#[tokio::test]
async fn failed_items_text_never_reaches_bundle_files() {
    let items = [
        "https://sudact.ru/regular/doc/AbCdEf0001/",
        "https://sudact.ru/regular/doc/AbCdEf0009/?regular-txt=Иванов+развод+алименты#snippet",
        "взыскание неустойки с ООО Ромашка",
        "https://sudact.ru/Petrov-alimenty/doc/AbCdEf0008/",
    ];
    let secrets = ["Иванов", "алименты", "Ромашка", "regular-txt", "Petrov"];
    let check = |root: &Path| {
        let written = all_written(root);
        assert!(written.iter().any(|(n, _)| n.ends_with("README.md")));
        for (name, text) in &written {
            for s in secrets {
                assert!(!text.contains(s), "{s} в {name}:\n{text}");
            }
        }
        let readme = &written
            .iter()
            .find(|(n, _)| n.ends_with("README.md") && !n.contains('!'))
            .unwrap()
            .1;
        assert!(
            readme.contains("- https://sudact.ru/regular/doc/AbCdEf0009/ — not_found:"),
            "{readme}"
        );
        assert!(
            readme.contains("- элемент №3 списка items — invalid_argument:"),
            "{readme}"
        );
        assert!(
            readme.contains("- элемент №4 списка items — invalid_argument:"),
            "{readme}"
        );
    };
    let raw_in_response = |out: &ExportOutput| {
        let mut failed: Vec<&str> = out.failed.iter().map(|f| f.item.as_str()).collect();
        failed.sort_unstable();
        let mut want = items[1..].to_vec();
        want.sort_unstable();
        assert_eq!(failed, want);
    };

    // Папкой (stdio).
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeUpstream::empty();
    fake.with_decision(act(Section::Regular, "AbCdEf0001", "2-1/2025"));
    let svc = services_with(&fake, files_cfg(tmp.path()), memory_store());
    let out = svc.export(input(&items), token()).await.unwrap();
    assert_eq!(out.files.len(), 1);
    raw_in_response(&out);
    check(tmp.path());

    // Ссылками (HTTP): каталог сервера и архив.
    let tmp = tempfile::tempdir().unwrap();
    let store = link_store(tmp.path(), Some("https://mcp.example.org"));
    let cfg = ServicesConfig {
        export: ExportConfig::Link(store),
        ..config(Profile::None)
    };
    let svc = services_with(&fake, cfg, memory_store());
    let out = svc.export(input(&items), token()).await.unwrap();
    raw_in_response(&out);
    check(tmp.path());
}

/// Акты законодательства: имя файла без косых, всегда полный текст с
/// навигацией и оглавлением, опознаваемая строка index.md, без текста запроса
/// из ссылки; section=law с идентификатором суда — отказ по элементу.
#[tokio::test]
async fn law_acts_are_exported_in_full() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeUpstream::empty();
    fake.with_decision(law_decision(STATIA_330, "law_statia-330.html"));
    fake.with_decision(law_decision(GLAVA_23, "law_glava-23.html"));
    let svc = services_with(&fake, files_cfg(tmp.path()), memory_store());
    let mut i = input(&[
        &format!("https://sudact.ru/law/{STATIA_330}/?law-txt=неустойка+секрет&_=1#a"),
        GLAVA_23,
        "T13cdsfA411P",
    ]);
    i.section = Some(Section::Law);
    i.text = Some(ExportText::Operative);
    i.name = Some("law".into());
    let out = svc.export(i, token()).await.unwrap();
    let files: Vec<&str> = out.files.iter().map(|f| f.file.as_str()).collect();
    assert_eq!(
        files,
        [
            "acts/law_gk-rf-chast1__razdel-iii__podrazdel-1_1__glava-23__ss-2_3__statia-330.md",
            "acts/law_gk-rf-chast1__razdel-iii__podrazdel-1_1__glava-23.md",
        ]
    );
    assert_eq!(
        out.files[0].url,
        format!("https://sudact.ru/law/{STATIA_330}/")
    );
    assert_eq!(
        out.files[0].resource_uri,
        format!("sudact://act/law/{STATIA_330}")
    );
    assert!(out.files[0].court.is_none() && out.files[0].case_number.is_none());
    // Идентификатор суда при section=law — отказ без запроса к сайту.
    assert_eq!(out.failed.len(), 1);
    assert_eq!(out.failed[0].item, "T13cdsfA411P");
    assert_eq!(out.failed[0].error.code, ErrorCode::InvalidArgument);
    assert!(
        fake.decision_refs()
            .iter()
            .all(|r| r.section == Section::Law),
        "{:?}",
        fake.decision_refs()
    );
    assert!(
        out.notes
            .iter()
            .any(|n| n.starts_with("text=operative к актам законодательства не применяется")),
        "{:?}",
        out.notes
    );

    let dir = PathBuf::from(out.dir.as_deref().unwrap());
    let md = read(dir.join(&out.files[0].file));
    assert!(md.contains("\ntext: full\n"), "{md}");
    assert!(md.contains("2. Кредитор не вправе требовать уплаты неустойки"));
    assert!(md.contains("## Навигация"));
    let glava = read(dir.join(&out.files[1].file));
    let toc = &glava[glava.find("## Оглавление").unwrap()..];
    assert_eq!(
        toc.lines()
            .filter(|l| l.trim_start().starts_with("- "))
            .count(),
        90
    );

    // index.md: название акта на месте суда, ссылки экранированы.
    let index = read(dir.join("index.md"));
    assert!(
        index.contains(
            "| 1 | [acts/law\\_gk-rf-chast1\\_\\_razdel-iii\\_\\_podrazdel-1\\_1\\_\\_glava-23\\_\\_ss-2\\_3\\_\\_statia-330.md]\
             (acts/law_gk-rf-chast1__razdel-iii__podrazdel-1_1__glava-23__ss-2_3__statia-330.md) \
             | Статья 330 ГК РФ. Понятие неустойки. | — |"
        ),
        "{index}"
    );
    // index.csv: колонки прежние, суда нет.
    let csv = read(dir.join("index.csv"));
    assert!(csv.contains(
        "\r\nacts/law_gk-rf-chast1__razdel-iii__podrazdel-1_1__glava-23.md;gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23;law;https://sudact.ru/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/;;;;;;"
    ), "{csv}");
    let readme = read(dir.join("README.md"));
    assert!(
        readme.contains("Акты законодательства (`law_<путь>.md`"),
        "{readme}"
    );
    assert!(
        readme.contains("- T13cdsfA411P — invalid_argument:"),
        "{readme}"
    );
    for (name, text) in all_written(tmp.path()) {
        for secret in ["law-txt", "секрет"] {
            assert!(!text.contains(secret), "{secret} в {name}");
        }
    }
    // Ответ: строка файла без «даты не извлечены».
    let text = out.render();
    assert!(
        text.contains(
            "2. acts/law_gk-rf-chast1__razdel-iii__podrazdel-1_1__glava-23.md — законодательство; "
        ),
        "{text}"
    );
    assert!(!text.contains("даты не извлечены"), "{text}");
}

#[tokio::test]
async fn nothing_exported_is_an_error_and_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeUpstream::empty();
    let svc = services_with(&fake, files_cfg(tmp.path()), memory_store());
    let e = svc
        .export(
            input(&["https://sudact.ru/regular/doc/AbCdEf0009/"]),
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert!(
        e.message.contains("Ни один акт не выгружен (1 из 1)"),
        "{}",
        e.message
    );
    assert!(e.action.is_some());
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
}

/// Срок диалога: новые запросы — до 3/4 срока, начатый ждётся до `stop`;
/// не успевшие — в failed с upstream_timeout и советом повторить.
#[tokio::test]
async fn deadline_returns_what_is_done() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeUpstream::empty();
    let ids = [
        "AbCdEf0001",
        "AbCdEf0002",
        "AbCdEf0003",
        "AbCdEf0004",
        "AbCdEf0005",
    ];
    for d in ids {
        fake.with_decision(act(Section::Regular, d, "2-1/2025"));
    }
    *fake.decision_delay.lock().unwrap() = Some(Duration::from_millis(700));
    let cfg = ServicesConfig {
        deadline: Duration::from_millis(2400),
        ..files_cfg(tmp.path())
    };
    let svc = services_with(&fake, cfg, memory_store());
    let mut i = input(&ids);
    i.section = Some(Section::Regular);
    let started = Instant::now();
    let out = svc.export(i, token()).await.unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(2400),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(out.files.len(), 2, "{out:?}");
    assert_eq!(out.failed.len(), 3);
    for f in &out.failed {
        assert_eq!(f.error.code, ErrorCode::UpstreamTimeout);
        assert_eq!(
            f.error.action.as_deref(),
            Some("Повторите вызов — полученные акты уже в кэше.")
        );
    }
    // Третий начат и не дождался; четвёртый и пятый не запрашивались.
    assert!(out.failed[0].error.message.starts_with("Акт не получен"));
    assert!(
        out.failed[2]
            .error
            .message
            .starts_with("Акт не запрашивался")
    );
    assert_eq!(fake.decision_refs().len(), 3);
    let items: Vec<&str> = out.failed.iter().map(|f| f.item.as_str()).collect();
    assert_eq!(items, ["AbCdEf0003", "AbCdEf0004", "AbCdEf0005"]);
    let dir = PathBuf::from(out.dir.unwrap());
    assert_eq!(std::fs::read_dir(dir.join("acts")).unwrap().count(), 2);
}

/// Кэш актов выключен (`--no-doc-cache`): повтор вызова прочтёт всё заново,
/// поэтому совет «полученные акты уже в кэше» был бы ложью.
#[tokio::test]
async fn deadline_advice_without_doc_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeUpstream::empty();
    let ids = ["AbCdEf0001", "AbCdEf0002", "AbCdEf0003"];
    for d in ids {
        fake.with_decision(act(Section::Regular, d, "2-1/2025"));
    }
    *fake.decision_delay.lock().unwrap() = Some(Duration::from_millis(700));
    let cfg = ServicesConfig {
        deadline: Duration::from_millis(2400),
        ..files_cfg(tmp.path())
    };
    let store = sudact_mcp::store::Store::open(
        None,
        sudact_mcp::store::StoreConfig {
            doc_cache_enabled: false,
            ..sudact_mcp::store::StoreConfig::default()
        },
    )
    .unwrap();
    let svc = services_with(&fake, cfg, store);
    let mut i = input(&ids);
    i.section = Some(Section::Regular);
    let out = svc.export(i, token()).await.unwrap();
    assert!(!out.failed.is_empty(), "{out:?}");
    for f in &out.failed {
        assert_eq!(f.error.code, ErrorCode::UpstreamTimeout);
        let action = f.error.action.as_deref().unwrap();
        assert!(!action.contains("уже в кэше"), "{action}");
        assert!(action.contains("--no-doc-cache"), "{action}");
        assert!(action.contains("items"), "{action}");
    }
    let readme = read(PathBuf::from(out.dir.as_deref().unwrap()).join("README.md"));
    assert!(!readme.contains("уже в кэше"), "{readme}");
}

fn job_rows_stub(total: u32, rows: Vec<SampleRow>) -> JobRowsFn {
    Arc::new(move |job_id: String, max: u32| {
        let rows = rows.clone();
        async move {
            if job_id != "job1" {
                return Err(ToolError::new(
                    ErrorCode::JobNotFound,
                    format!("Задание {job_id} не найдено."),
                ));
            }
            assert_eq!(max, EXPORT_MAX_JOB_ROWS);
            Ok(JobRows {
                job_id,
                state: JobState::Done,
                total_rows: total,
                rows,
                report: None,
                bound: sudact_mcp::export::JobBound {
                    tag: sudact_mcp::export::JobTag {
                        store: "db".into(),
                        key: "k".into(),
                    },
                    not_after: Utc::now() + chrono::Duration::hours(24),
                },
            })
        }
        .boxed()
    })
}

fn row(i: u32, doc: &str, weight: f64) -> SampleRow {
    SampleRow {
        index: i,
        part: "2025-01-01..2025-06-30".into(),
        weight,
        card: card(Section::Regular, doc, "Решение", "фрагмент"),
        header: None,
        text_excerpt: None,
        text_error: None,
    }
}

#[tokio::test]
async fn job_export_carries_parts_and_weights_and_truncates() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeUpstream::empty();
    fake.with_decision(act(Section::Regular, "AbCdEf0001", "2-1/2025"));
    fake.with_decision(act(Section::Regular, "AbCdEf0002", "2-2/2025"));
    let upstream: Arc<dyn Upstream> = fake.clone();
    let svc = Services::new(ServicesDeps {
        cfg: files_cfg(tmp.path()),
        upstream,
        source: None,
        store: memory_store(),
        dicts: Arc::new(Dicts::embedded().clone()),
        jobs_summary: None,
        job_rows: Some(job_rows_stub(
            250,
            vec![row(0, "AbCdEf0001", 12.5), row(1, "AbCdEf0002", 1.0 / 3.0)],
        )),
    });
    let out = svc
        .export(
            ExportInput {
                job_id: Some(" job1 ".into()),
                section: Some(Section::Arbitral),
                ..ExportInput::default()
            },
            token(),
        )
        .await
        .unwrap();
    assert!(out.truncated);
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("В задании 250 строк: выгружены первые 2"))
    );
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("section с job_id не нужен"))
    );
    assert_eq!(out.files.len(), 2);
    assert_eq!(out.files[0].weight, Some(12.5));
    assert_eq!(out.files[0].part.as_deref(), Some("2025-01-01..2025-06-30"));
    let dir = PathBuf::from(out.dir.as_deref().unwrap());
    let csv = read(dir.join("index.csv"));
    let lines: Vec<&str> = csv.split("\r\n").collect();
    assert!(lines[0].ends_with(";chars;part;weight"), "{}", lines[0]);
    assert!(
        lines[1].ends_with(";2025-01-01..2025-06-30;12,5"),
        "{}",
        lines[1]
    );
    assert!(lines[2].ends_with(";0,333333"), "{}", lines[2]);
    let readme = read(dir.join("README.md"));
    assert!(readme.contains("## Выборка"));
    assert!(readme.contains("Оценочная статистика по доступной выборке, не генеральная."));
    assert!(readme.contains("- Задание: job1, состояние: завершено (done)."));
    assert!(readme.contains("Строк в задании: 250; выгружено актов: 2."));
    assert!(readme.contains("Отчёта о методике нет"));
    let index = read(dir.join("index.md"));
    assert!(index.contains("| Часть | Вес |"));
    assert!(index.contains("| 12,5 |"));
    let text = out.render();
    assert!(
        text.contains("часть 2025-01-01..2025-06-30; вес 12,5"),
        "{text}"
    );

    let e = svc
        .export(
            ExportInput {
                job_id: Some("nope".into()),
                ..ExportInput::default()
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::JobNotFound);
}

// ---------------------------------------------------------------- ссылки

#[derive(Clone)]
struct Dummy;
impl ServerHandler for Dummy {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}

fn http_app(store: Option<LinkStore>) -> axum::Router {
    let cfg = HttpConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        public_hosts: vec!["mcp.example.org".into()],
        bearer: BearerCheck::new(Vec::new()),
        secret_path: None,
        insecure_no_auth: false,
        exports: store,
    };
    let ready: ReadyFn = Arc::new(|| {
        Box::pin(async {
            ReadyReport {
                ready: true,
                details: serde_json::json!({}),
            }
        })
    });
    router(|| Ok(Dummy), &cfg, ready, CancellationToken::new())
}

/// Ответ так, как его сравнивают: код, заголовки, тело.
async fn fetch(
    app: &axum::Router,
    method: Method,
    path: &str,
) -> (StatusCode, Vec<(String, String)>, Vec<u8>) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "mcp.example.org")
        .body(Body::empty())
        .unwrap();
    let r = app.clone().oneshot(req).await.unwrap();
    let status = r.status();
    let mut headers: Vec<(String, String)> = r
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or_default().to_string()))
        .collect();
    headers.sort();
    let body = axum::body::to_bytes(r.into_body(), 64 << 20)
        .await
        .unwrap()
        .to_vec();
    (status, headers, body)
}

fn header_of<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

fn link_store(root: &Path, base: Option<&str>) -> LinkStore {
    LinkStore::new(
        root.to_path_buf(),
        base.map(str::to_string),
        Duration::from_secs(3600),
        DEFAULT_CAP_BYTES,
    )
}

#[tokio::test]
async fn link_delivery_without_public_url_explains_and_spends_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeUpstream::empty();
    fake.with_decision(act(Section::Regular, "AbCdEf0001", "2-1/2025"));
    let cfg = ServicesConfig {
        export: ExportConfig::Link(link_store(tmp.path(), None)),
        ..config(Profile::None)
    };
    let svc = services_with(&fake, cfg, memory_store());
    let e = svc
        .export(
            input(&["https://sudact.ru/regular/doc/AbCdEf0001/"]),
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Internal);
    assert!(e.message.contains("--public-url"), "{}", e.message);
    assert!(fake.decision_refs().is_empty());
}

#[tokio::test]
async fn link_delivery_end_to_end_through_the_router() {
    let tmp = tempfile::tempdir().unwrap();
    let store = link_store(
        &tmp.path().join("exports"),
        Some("https://mcp.example.org/"),
    );
    let fake = FakeUpstream::empty();
    fake.with_decision(act(Section::Regular, "AbCdEf0001", "2-1/2025"));
    fake.with_decision(act(Section::Arbitral, "AbCdEf0002", "А40-2/2025"));
    let cfg = ServicesConfig {
        export: ExportConfig::Link(store.clone()),
        ..config(Profile::None)
    };
    let svc = services_with(&fake, cfg, memory_store());
    let mut i = input(&[
        "https://sudact.ru/regular/doc/AbCdEf0001/",
        "https://sudact.ru/arbitral/doc/AbCdEf0002/",
    ]);
    i.name = Some("practice".into());
    let out = svc.export(i, token()).await.unwrap();
    assert_eq!(out.delivery, ExportDelivery::Link);
    assert!(out.dir.is_none());
    let zip_url = out.zip_url.clone().unwrap();
    let prefix = "https://mcp.example.org/x/";
    let token = zip_url
        .strip_prefix(prefix)
        .and_then(|r| r.strip_suffix("/bundle.zip"))
        .expect("адрес архива")
        .to_string();
    assert_eq!(token.len(), 64);
    assert_eq!(
        out.index_url.as_deref(),
        Some(format!("{prefix}{token}/index.md").as_str())
    );
    let expires = chrono::DateTime::parse_from_rfc3339(out.expires_at.as_deref().unwrap()).unwrap();
    let left = expires.with_timezone(&Utc) - Utc::now();
    assert!(left > chrono::Duration::minutes(59) && left <= chrono::Duration::hours(1));
    for f in &out.files {
        assert_eq!(
            f.download_url.as_deref(),
            Some(format!("{prefix}{token}/{}", f.file).as_str())
        );
    }
    let text = out.render();
    assert!(
        text.contains(&format!("Архив (все файлы): {zip_url}")),
        "{text}"
    );
    assert!(text.contains("ссылки действуют до"), "{text}");
    assert!(!text.contains("УНИКАЛЬНО"));

    let app = http_app(Some(store.clone()));
    let path = |p: &str| format!("/x/{token}/{p}");

    // Архив: все файлы набора в папке с именем набора.
    let (status, headers, body) = fetch(&app, Method::GET, &path("bundle.zip")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header_of(&headers, "content-type"), Some("application/zip"));
    assert_eq!(
        header_of(&headers, "content-disposition"),
        Some("attachment; filename=\"practice.zip\"")
    );
    assert_eq!(
        header_of(&headers, "x-content-type-options"),
        Some("nosniff")
    );
    assert_eq!(
        header_of(&headers, "content-length"),
        Some(body.len().to_string().as_str())
    );
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(body.clone())).unwrap();
    let mut names: Vec<String> = zip
        .file_names()
        .map(|n| n.expect("имя в архиве").into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "practice/README.md",
            "practice/acts/arbitral_AbCdEf0002.md",
            "practice/acts/regular_AbCdEf0001.md",
            "practice/index.csv",
            "practice/index.md",
        ]
    );
    let mut from_zip = String::new();
    std::io::Read::read_to_string(
        &mut zip.by_name("practice/acts/regular_AbCdEf0001.md").unwrap(),
        &mut from_zip,
    )
    .unwrap();

    // Отдельный файл — тот же, что в архиве.
    let (status, headers, body) =
        fetch(&app, Method::GET, &path("acts/regular_AbCdEf0001.md")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        header_of(&headers, "content-type"),
        Some("text/markdown; charset=utf-8")
    );
    assert!(header_of(&headers, "content-disposition").is_none());
    assert_eq!(String::from_utf8(body).unwrap(), from_zip);
    let (status, headers, body) = fetch(&app, Method::GET, &path("index.csv")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        header_of(&headers, "content-type"),
        Some("text/csv; charset=utf-8")
    );
    assert_eq!(&body[..3], b"\xEF\xBB\xBF");
    let (status, _, body) = fetch(&app, Method::GET, &path("index.md")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        String::from_utf8(body)
            .unwrap()
            .starts_with("# Оглавление выгрузки practice")
    );

    // HEAD: те же заголовки, без тела.
    let (_, get_headers, get_body) = fetch(&app, Method::GET, &path("bundle.zip")).await;
    let (status, headers, body) = fetch(&app, Method::HEAD, &path("bundle.zip")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_empty());
    assert_eq!(headers, get_headers);
    assert_eq!(
        header_of(&headers, "content-length"),
        Some(get_body.len().to_string().as_str())
    );

    // Неизвестное неотличимо от несуществующего адреса.
    let get_ref = fetch(&app, Method::GET, "/nope").await;
    assert_eq!(get_ref.0, StatusCode::NOT_FOUND);
    let other = "0".repeat(64);
    for p in [
        format!("/x/{other}/README.md"),
        format!("/x/{}/README.md", token.to_uppercase()),
        format!("/x/{}/README.md", &token[..63]),
        path("manifest.json"),
        path("files/README.md"),
        path("../manifest.json"),
        path("%2e%2e/manifest.json"),
        path("acts/..%2F..%2Fmanifest.json"),
        path("acts/../README.md"),
        path("acts"),
        path("README.md%00"),
        path("README.MD"),
        path(""),
        format!("/x/{token}"),
        "/x/%FF/README.md".to_string(),
        format!("/x/../{token}/README.md"),
    ] {
        assert_eq!(fetch(&app, Method::GET, &p).await, get_ref, "{p}");
    }
    let head_ref = fetch(&app, Method::HEAD, "/nope").await;
    assert_eq!(
        fetch(&app, Method::HEAD, &format!("/x/{other}/README.md")).await,
        head_ref
    );
    // Другой метод на настоящий файл — тот же 404, что у неизвестного адреса.
    let post_ref = fetch(&app, Method::POST, "/nope").await;
    for m in [Method::POST, Method::PUT, Method::DELETE] {
        assert_eq!(
            fetch(&app, m.clone(), &path("README.md")).await,
            post_ref,
            "{m}"
        );
    }
    // Без каталога выгрузок маршрута нет вовсе — тот же ответ.
    let bare = http_app(None);
    assert_eq!(fetch(&bare, Method::GET, &path("README.md")).await, get_ref);

    // Срок: истёкший набор не отдаётся и удаляется обслуживанием.
    let old = Bundle {
        name: "old".into(),
        files: vec![BundleFile {
            path: "README.md".into(),
            bytes: b"old".to_vec(),
        }],
    };
    let past = Utc::now() - chrono::Duration::hours(2);
    let expired = store.publish(&old, b"zip", past).unwrap();
    assert!(store.root().join(&expired.token).is_dir());
    assert_eq!(
        fetch(
            &app,
            Method::GET,
            &format!("/x/{}/README.md", expired.token)
        )
        .await,
        get_ref
    );
    let st = store.cleanup(Utc::now()).unwrap();
    assert_eq!((st.expired, st.kept), (1, 1));
    assert!(!store.root().join(&expired.token).exists());
    // Действующий набор по-прежнему отдаётся.
    assert_eq!(
        fetch(&app, Method::GET, &path("index.md")).await.0,
        StatusCode::OK
    );
}
