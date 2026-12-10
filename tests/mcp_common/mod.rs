//! Общее для тестов слоя MCP: выходные структуры, собранные вручную, и
//! подделка источника ответов, которая не обращается ни к сети, ни к хранилищу.
#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use chrono::NaiveDate;
use sudact_mcp::api::*;
use sudact_mcp::domain::ids::doc_url;
use sudact_mcp::domain::{
    Card, DocId, EntityId, EntityKind, EntityLink, EntityRef, ErrorCode, Header, LawLink, LawNav,
    LawTocEntry, PageLinks, Quoted, RelatedDoc, SearchPath, Section, ToolError,
};
use sudact_mcp::mcp::{Backend, McpConfig, SudactMcp};
use tokio_util::sync::CancellationToken;

/// Фрагмент длиной около 300 символов — как в типовой выдаче.
pub fn snippet() -> String {
    let base = "Суд, оценив представленные доказательства, пришёл к выводу о явной несоразмерности \
                неустойки последствиям нарушения обязательства и счёл возможным снизить её размер \
                на основании статьи 333 ГК РФ с учётом компенсационной природы неустойки, периода \
                просрочки, отсутствия доказательств наступления для истца тяжёлых последствий.";
    base.chars().take(300).collect()
}

pub fn doc_id(i: usize) -> DocId {
    DocId::parse(&format!("AbCd{i:04}xyZ")).expect("doc_id")
}

pub fn card(section: Section, i: usize) -> Card {
    let id = doc_id(i);
    let arbitral = section == Section::Arbitral;
    Card {
        sudact_title: if arbitral {
            format!("Решение от 12 марта 2025 г. по делу № А40-{i}/2025")
        } else {
            format!("Решение № 2-{i}/2025 от 12 марта 2025 г. по делу № 2-{i}/2025")
        },
        court: Some(if arbitral {
            "Арбитражный суд города Москвы (АС города Москвы)".into()
        } else {
            "Никулинский районный суд (Город Москва) - Гражданское".into()
        }),
        court_canonical: Some(if arbitral {
            "Арбитражный суд города Москвы (АС города Москвы)".into()
        } else {
            "Никулинский районный суд (Город Москва)".into()
        }),
        category: if arbitral {
            None
        } else {
            Some("Гражданское".into())
        },
        dispute: arbitral.then(|| {
            "Экономические споры по гражданским правоотношениям, о неисполнении или ненадлежащем исполнении обязательств по договорам поставки".into()
        }),
        case_number: Some(if arbitral {
            format!("А40-{i}/2025")
        } else {
            format!("2-{i}/2025")
        }),
        url: format!("https://sudact.ru/{}/doc/{id}/", section.as_str()),
        doc_id: id,
        section,
        snippet: snippet(),
        law_part: None,
        title_date: None,
    }
}

/// Путь статьи закона для тестов.
pub const LAW_ARTICLE: &str = "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/statia-330";

/// Карточка выдачи законодательства: без суда и номера дела, с местом в акте.
pub fn law_card(path: &str, law_part: Option<&str>) -> Card {
    let id = DocId::parse_law(path).expect("путь");
    Card {
        url: doc_url(Section::Law, &id),
        doc_id: id,
        section: Section::Law,
        sudact_title:
            "\"Гражданский кодекс Российской Федерации (часть первая)\" от 30.11.1994 N 51-ФЗ"
                .into(),
        court: None,
        court_canonical: None,
        category: None,
        dispute: None,
        case_number: None,
        snippet: String::new(),
        law_part: law_part.map(str::to_string),
        title_date: None,
    }
}

pub fn law_link(path: &str, title: &str) -> LawLink {
    let doc_id = DocId::parse_law(path).expect("путь");
    LawLink {
        url: doc_url(Section::Law, &doc_id),
        doc_id,
        title: title.into(),
    }
}

/// Ответ `sudact_get_decision` по главе закона: текст и `toc` пунктов
/// оглавления (статьи главы, уровень 1), всего на странице — `total`.
pub fn law_decision_output(text: String, toc: usize, total: usize) -> DecisionOutput {
    let path = "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23";
    let id = DocId::parse_law(path).expect("путь");
    DecisionOutput {
        source: SOURCE.into(),
        url: doc_url(Section::Law, &id),
        doc_id: id,
        section: Section::Law,
        sudact_title: "Глава 23. Обеспечение исполнения обязательств".into(),
        court: None,
        court_canonical: None,
        category: None,
        header: Header::default(),
        char_count: text.chars().count(),
        view: View::Full,
        offset: 0,
        text: Some(text),
        gap: None,
        next_offset: None,
        fragments: vec![],
        related: vec![],
        links: PageLinks::default(),
        law: Some(LawNav {
            breadcrumbs: vec![
                law_link(
                    "gk-rf-chast1",
                    "Гражданский кодекс Российской Федерации (часть первая) от 30.11.1994 N 51-ФЗ (ред. от 10.06.2026)",
                ),
                law_link(
                    "gk-rf-chast1/razdel-iii",
                    "Раздел III. Общая часть обязательственного права",
                ),
                law_link(
                    "gk-rf-chast1/razdel-iii/podrazdel-1_1",
                    "Подраздел 1. Общие положения об обязательствах",
                ),
            ],
            prev: Some(law_link(
                "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-22",
                "Глава 22. Исполнение обязательств",
            )),
            next: None,
            contents: (0..toc)
                .map(|i| LawTocEntry {
                    link: law_link(
                        &format!("{path}/statia-{}", 329 + i),
                        &format!(
                            "Статья {}. Положение об обеспечении исполнения обязательств",
                            329 + i
                        ),
                    ),
                    level: 1 + u8::from(i % 3 == 2),
                    has_children: false,
                })
                .collect(),
            contents_total: total,
            practice_article: None,
        }),
        from_cache: false,
        notes: vec![],
        truncated: false,
    }
}

pub fn section_result(section: Section, n: usize) -> SectionResult {
    SectionResult {
        section,
        status: SectionStatus::Ok,
        total_found: Some(3320),
        total_is_lower_bound: false,
        path: SearchPath::Ajax,
        date_filter_suspect: false,
        relaxed_fallback: false,
        relaxed_preview: vec![],
        scanned: None,
        rejected: Default::default(),
        error: None,
        results: (0..n).map(|i| card(section, i)).collect(),
        series: vec![],
    }
}

pub fn search_output(sections: &[(Section, usize)]) -> SearchOutput {
    SearchOutput {
        source: SOURCE.into(),
        evidence: EVIDENCE_RAW_SNIPPET.into(),
        article: Some("Статья 333. Уменьшение неустойки(ГК РФ)".into()),
        article_variants: vec![],
        proceeding: None,
        sections: sections
            .iter()
            .map(|(s, n)| section_result(*s, *n))
            .collect(),
        sections_skipped: vec![],
        notes: vec![],
        hints: vec![],
        next_steps: vec![],
        companion_hint: None,
        next_cursor: None,
        truncated: false,
    }
}

fn quoted<T>(value: T, quote: &str) -> Option<Quoted<T>> {
    Some(Quoted {
        value,
        quote: quote.into(),
    })
}

pub fn header() -> Header {
    Header {
        court: quoted(
            "Никулинский районный суд города Москвы".to_string(),
            "Никулинский районный суд города Москвы в составе председательствующего судьи Иванова И. И.",
        ),
        case_number: quoted("2-5/2025".to_string(), "Дело № 2-5/2025"),
        act_kind: quoted("РЕШЕНИЕ".to_string(), "Р Е Ш Е Н И Е"),
        date_resolutive: quoted(
            NaiveDate::from_ymd_opt(2025, 3, 12).expect("дата"),
            "12 марта 2025 года",
        ),
        date_full: None,
    }
}

pub fn decision_output(text: String, offset: usize, char_count: usize) -> DecisionOutput {
    let id = doc_id(5);
    DecisionOutput {
        source: SOURCE.into(),
        url: format!("https://sudact.ru/regular/doc/{id}/"),
        doc_id: id,
        section: Section::Regular,
        sudact_title: "Решение № 2-5/2025 от 12 марта 2025 г. по делу № 2-5/2025".into(),
        court: Some("Никулинский районный суд (Город Москва) - Гражданское".into()),
        court_canonical: Some("Никулинский районный суд (Город Москва)".into()),
        category: Some("Гражданское".into()),
        header: header(),
        char_count,
        view: View::Full,
        offset,
        text: Some(text),
        gap: None,
        next_offset: None,
        fragments: vec![],
        related: vec![RelatedDoc {
            doc_id: doc_id(6),
            section: Section::Regular,
            title: "Апелляционное определение по делу № 33-100/2025".into(),
            url: format!("https://sudact.ru/regular/doc/{}/", doc_id(6)),
        }],
        links: PageLinks {
            court: Some(EntityLink {
                name: "Никулинский районный суд".into(),
                target: EntityRef {
                    section: Section::Regular,
                    kind: EntityKind::Court,
                    id: EntityId::parse("CourtAbc123").expect("id"),
                },
                url: "https://sudact.ru/regular/court/CourtAbc123/".into(),
            }),
            judges: vec![],
            participants: vec![],
        },
        law: None,
        from_cache: false,
        notes: vec![],
        truncated: false,
    }
}

pub fn sample_row(i: u32, excerpt_chars: usize) -> SampleRow {
    SampleRow {
        index: i,
        part: "2025".into(),
        weight: 12.5,
        card: card(Section::Regular, i as usize),
        header: Some(header()),
        text_excerpt: Some("Текст акта. ".repeat(excerpt_chars / 12 + 1)),
        text_error: None,
    }
}

/// Выгруженный акт: суд, дело, даты, длина файла.
pub fn export_file(i: usize, link: bool) -> ExportFile {
    let id = doc_id(i);
    let file = format!("acts/regular_{id}.md");
    ExportFile {
        url: format!("https://sudact.ru/regular/doc/{id}/"),
        resource_uri: format!("sudact://act/regular/{id}"),
        download_url: link.then(|| format!("https://mcp.example.org/x/{}/{file}", "ab".repeat(32))),
        file,
        doc_id: id,
        section: Section::Regular,
        chars: 12_345,
        act_kind: Some("РЕШЕНИЕ".into()),
        case_number: Some(format!("2-{i}/2025")),
        date_resolutive: Some("2025-03-12".into()),
        date_full: None,
        court: Some("Никулинский районный суд (Город Москва)".into()),
        part: None,
        weight: None,
    }
}

/// Ответ `sudact_export` с `n` файлами: папка или ссылки.
pub fn export_output(n: usize, link: bool) -> ExportOutput {
    let token = "ab".repeat(32);
    ExportOutput {
        delivery: if link {
            ExportDelivery::Link
        } else {
            ExportDelivery::Files
        },
        bundle: "sudact-20261202-a1b2c3".into(),
        dir: (!link).then(|| "/home/u/proj/sudact-export/sudact-20261202-a1b2c3".into()),
        zip_url: link.then(|| format!("https://mcp.example.org/x/{token}/bundle.zip")),
        index_url: link.then(|| format!("https://mcp.example.org/x/{token}/index.md")),
        expires_at: link.then(|| "2026-12-03T10:00:00Z".into()),
        files: (0..n).map(|i| export_file(i, link)).collect(),
        failed: vec![],
        notes: vec![],
        truncated: false,
    }
}

pub fn status_output() -> StatusOutput {
    StatusOutput {
        version: "0.2.1".into(),
        parser_version: 1,
        dicts_built_at: "2026-12-01".into(),
        profile: "none".into(),
        tools: vec!["sudact_search".into()],
        search_path: "ajax".into(),
        upstream: serde_json::json!({"breaker": "closed", "daily_used": 12}),
        store: serde_json::json!({"documents": 3}),
        canary: None,
        jobs: None,
        notes: vec![],
    }
}

/// Подделка источника ответов.
#[derive(Default)]
pub struct Fake {
    /// Задержка `search` (для проверки срока диалога и хода выполнения).
    pub search_delay: Duration,
    /// `search` возвращает ошибку `upstream_blocked`.
    pub search_fails: bool,
    /// Сколько раз вызывался `search`.
    pub search_calls: AtomicUsize,
    /// Токен отмены, переданный в `search`, сработал.
    pub search_cancelled: Arc<AtomicBool>,
    /// Сколько раз читался ресурс акта.
    pub act_calls: AtomicUsize,
    /// Токен отмены, переданный в `act_resource`, сработал.
    pub act_cancelled: Arc<AtomicBool>,
}

impl Fake {
    pub fn new() -> Arc<Fake> {
        Arc::new(Fake::default())
    }
}

#[async_trait]
impl Backend for Fake {
    async fn search(
        &self,
        _input: SearchInput,
        cancel: CancellationToken,
    ) -> Result<SearchOutput, ToolError> {
        self.search_calls.fetch_add(1, Ordering::SeqCst);
        let flag = self.search_cancelled.clone();
        let watch = cancel.clone();
        tokio::spawn(async move {
            watch.cancelled().await;
            flag.store(true, Ordering::SeqCst);
        });
        if !self.search_delay.is_zero() {
            tokio::time::sleep(self.search_delay).await;
        }
        if self.search_fails {
            return Err(ToolError {
                retry_after_secs: Some(900),
                ..ToolError::new(ErrorCode::UpstreamBlocked, "sudact ограничил доступ.")
                    .with_action("Не повторяйте сейчас.")
            });
        }
        Ok(search_output(&[
            (Section::Regular, 3),
            (Section::Arbitral, 2),
        ]))
    }

    /// `view=full` — весь текст акта; по умолчанию (operative) — шапка и
    /// резолютив из длинного акта.
    async fn get_decision(
        &self,
        input: DecisionInput,
        _cancel: CancellationToken,
    ) -> Result<DecisionOutput, ToolError> {
        if input.view == Some(View::Full) {
            return Ok(decision_output("Текст акта.".into(), 0, 11));
        }
        let mut out = decision_output(
            "Дело № 2-5/2025\nРЕШЕНИЕ\n[…]\nРЕШИЛ:\nИск удовлетворить.".into(),
            0,
            5000,
        );
        out.view = input.view.unwrap_or_default();
        Ok(out)
    }

    async fn act_resource(
        &self,
        section: Section,
        doc_id: DocId,
        cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        self.act_calls.fetch_add(1, Ordering::SeqCst);
        match doc_id.as_str() {
            "Missing0001" => Err(ToolError::new(
                ErrorCode::NotFound,
                format!("Акта {doc_id} нет в разделе {section} на sudact."),
            )),
            "Blocked0001" => Err(ToolError {
                retry_after_secs: Some(900),
                ..ToolError::new(ErrorCode::UpstreamBlocked, "sudact ограничил доступ.")
            }),
            "Slow000001" => {
                // Будущее сценария бросают по сроку: отмену видит отдельная задача.
                let flag = self.act_cancelled.clone();
                tokio::spawn(async move {
                    cancel.cancelled().await;
                    flag.store(true, Ordering::SeqCst);
                });
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(String::new())
            }
            _ => Ok(format!(
                "---\ndoc_id: \"{doc_id}\"\nsection: {}\nsource: sudact\n---\n\n## Шапка\n\nДело № 2-5/2025\n",
                section.as_str()
            )),
        }
    }

    async fn find_case(
        &self,
        _input: FindCaseInput,
        _cancel: CancellationToken,
    ) -> Result<FindCaseOutput, ToolError> {
        Err(ToolError::new(ErrorCode::NotFound, "не используется"))
    }

    async fn find_court(
        &self,
        _input: FindCourtInput,
        _cancel: CancellationToken,
    ) -> Result<FindCourtOutput, ToolError> {
        panic!("паника в подделке");
    }

    /// `job_id` = "missing" — `job_not_found`; иначе набор из двух актов
    /// (ссылки — если задано имя `link`).
    async fn export(
        &self,
        input: ExportInput,
        _cancel: CancellationToken,
    ) -> Result<ExportOutput, ToolError> {
        if input.job_id.as_deref() == Some("missing") {
            return Err(ToolError::new(
                ErrorCode::JobNotFound,
                "Задание missing не найдено.",
            ));
        }
        Ok(export_output(2, input.name.as_deref() == Some("link")))
    }

    fn list_filters(&self, input: ListFiltersInput) -> Result<ListFiltersOutput, ToolError> {
        Ok(ListFiltersOutput {
            section: input.section,
            filters: vec![FilterInfo {
                param: "area".into(),
                has_values: true,
            }],
            area: vec![sudact_mcp::domain::DictEntry {
                code: "77".into(),
                name: "Город Москва".into(),
            }],
            instance: vec![],
            dicts_built_at: "2026-12-01".into(),
        })
    }

    async fn find_candidates(
        &self,
        _input: FindCandidatesInput,
        _cancel: CancellationToken,
    ) -> Result<FindCandidatesOutput, ToolError> {
        Err(ToolError::internal("не используется"))
    }

    async fn sample_start(
        &self,
        _input: SampleStartInput,
        _cancel: CancellationToken,
    ) -> Result<SampleStartOutput, ToolError> {
        Err(ToolError::internal("не используется"))
    }

    async fn sample_status(
        &self,
        input: SampleStatusInput,
    ) -> Result<SampleStatusOutput, ToolError> {
        Err(ToolError::new(
            ErrorCode::JobNotFound,
            format!("Задание {} не найдено.", input.job_id),
        ))
    }

    async fn sample_rows(&self, input: SampleRowsInput) -> Result<SampleRowsOutput, ToolError> {
        Ok(SampleRowsOutput {
            job_id: input.job_id,
            offset: 0,
            total_rows: 2,
            rows: vec![sample_row(0, 100), sample_row(1, 100)],
            next_offset: None,
            notes: vec![],
            truncated: false,
        })
    }

    async fn status(&self) -> Result<StatusOutput, ToolError> {
        Ok(status_output())
    }

    fn guide(&self, _input: GuideInput) -> Result<GuideOutput, ToolError> {
        Ok(GuideOutput {
            topic: None,
            title: None,
            content: None,
            topics: vec![GuideTopicInfo {
                id: "overview".into(),
                title: "Обзор".into(),
            }],
        })
    }
}

/// Обработчик поверх подделки.
pub fn server(fake: Arc<Fake>, cfg: McpConfig) -> SudactMcp {
    SudactMcp::with_backend(fake, cfg)
}

/// Настройка со `structuredContent` и схемами выхода (`--structured-output`).
pub fn structured() -> McpConfig {
    McpConfig {
        structured_output: true,
        ..McpConfig::default()
    }
}
