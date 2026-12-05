//! `sudact_get_decision` (architecture.md, 6.1–6.3, 8.4).
//!
//! Ссылка от пользователя сводится к паре «раздел, идентификатор»; голый
//! идентификатор без раздела ищется по разделам по очереди. «Нет такой
//! страницы» в одном разделе ведёт к следующему, любая другая ошибка
//! возвращается сразу: сбой нельзя выдавать за «акта нет».
//!
//! Режим по умолчанию — `operative` (шапка и резолютивная часть): полный
//! текст в контексте модели дорог и выдаётся только по `view=full`, окнами.
//! Акт целиком — ресурс `sudact://act/{section}/{doc_id}` ([`act_markdown`]):
//! тот же путь чтения (кэш, затем сайт) и тот же срок, раздел — из адреса.

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::Inner;
use super::common::{Clock, clean, with_cancel};
use super::markdown::{self, ActText};
use crate::api::{DecisionInput, DecisionOutput, SOURCE, TextFragment, TextGap, View};
use crate::domain::ids::{DocLocator, parse_doc_locator};
use crate::domain::{
    Decision, DocId, DocRef, ErrorCode, Priority, Section, ToolError, UpstreamError,
};
use crate::parse::parts::{GAP, HEAD_FALLBACK_CHARS, find_fragments, head, operative, slice_chars};

/// Окно текста по умолчанию и его предел.
pub(crate) const MAX_CHARS: usize = 30_000;

/// Радиус фрагмента вокруг совпадения и их предел.
const FIND_RADIUS: usize = 300;
const FIND_MAX: usize = 10;

/// Порядок перебора разделов для голого `doc_id`.
pub(super) const PROBE: [Section; 4] = [
    Section::Regular,
    Section::Arbitral,
    Section::Magistrate,
    Section::Vsrf,
];

pub(super) async fn run(
    inner: &Arc<Inner>,
    input: DecisionInput,
    cancel: CancellationToken,
) -> Result<DecisionOutput, ToolError> {
    let clock = Clock::start(inner.cfg.deadline);
    let work = tokio::time::timeout_at(clock.hard, get(inner.clone(), input));
    with_cancel(&cancel, async move {
        work.await.map_err(|_| {
            ToolError::new(
                ErrorCode::UpstreamTimeout,
                format!(
                    "Чтение акта: sudact не ответил за {} с; это не означает, что акта нет.",
                    clock.secs()
                ),
            )
            .with_action("Повторите вызов через минуту.")
        })?
    })
    .await
}

/// Акт целиком в Markdown для ресурса `sudact://act/{section}/{doc_id}`:
/// тот же путь, что у `sudact_get_decision` (сначала кэш, затем сайт), и тот
/// же срок диалога.
pub(super) async fn act_markdown(
    inner: &Arc<Inner>,
    section: Section,
    doc_id: DocId,
    cancel: CancellationToken,
) -> Result<String, ToolError> {
    let clock = Clock::start(inner.cfg.deadline);
    let inner = inner.clone();
    let refs = [DocRef::new(section, doc_id)];
    let work = tokio::time::timeout_at(clock.hard, async move {
        let (d, _) = read(&inner, &refs).await.map_err(|e| match e.code {
            ErrorCode::NotFound => e.with_action(
                "Проверьте раздел и doc_id в адресе ресурса: раздел виден в ссылке акта из выдачи.",
            ),
            _ => e,
        })?;
        Ok(markdown::act_markdown(&d, ActText::Full))
    });
    with_cancel(&cancel, async move {
        work.await.map_err(|_| {
            ToolError::new(
                ErrorCode::UpstreamTimeout,
                format!(
                    "Чтение акта: sudact не ответил за {} с; это не означает, что акта нет.",
                    clock.secs()
                ),
            )
            .with_action("Повторите чтение ресурса через минуту.")
        })?
    })
    .await
}

/// Акт из кэша или с сайта; второе значение — взят ли из кэша.
pub(super) async fn read(inner: &Inner, refs: &[DocRef]) -> Result<(Decision, bool), ToolError> {
    if let Some(src) = &inner.source {
        for r in refs {
            if let Some(d) = src.decision_cached(r).await {
                return Ok((d, true));
            }
        }
    }
    for r in refs {
        match inner.upstream.decision(r, Priority::Interactive).await {
            Ok(d) => return Ok((d, false)),
            Err(UpstreamError::NotFound) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(not_found(refs))
}

fn not_found(refs: &[DocRef]) -> ToolError {
    match refs {
        [one] => ToolError::new(
            ErrorCode::NotFound,
            format!(
                "Акта {} нет в разделе {} на sudact.",
                one.doc_id, one.section
            ),
        )
        .with_action("Проверьте ссылку; если раздел неизвестен, передайте только doc_id без section."),
        _ => ToolError::new(
            ErrorCode::NotFound,
            "Акта с таким doc_id нет ни в одном разделе sudact (regular, arbitral, magistrate, vsrf).",
        )
        .with_action("Проверьте doc_id или передайте полную ссылку на акт."),
    }
}

/// Какие ссылки пробовать: раздел из ссылки, из параметра или все по очереди.
fn candidates(input: &DecisionInput, notes: &mut Vec<String>) -> Result<Vec<DocRef>, ToolError> {
    let locator = parse_doc_locator(&input.url_or_id).map_err(|e| {
        ToolError::invalid(format!("url_or_id: {e}.")).with_action(
            "Передайте ссылку на акт sudact.ru (https://sudact.ru/раздел/doc/ID/) или doc_id из выдачи.",
        )
    })?;
    Ok(match locator {
        DocLocator::Ref(r) => {
            if let Some(s) = input.section
                && s != r.section
            {
                notes.push(format!(
                    "section = {s} не совпадает с разделом из ссылки ({}); взят раздел из ссылки.",
                    r.section
                ));
            }
            vec![r]
        }
        DocLocator::BareId(id) => match input.section {
            Some(s) => vec![DocRef::new(s, id)],
            None => PROBE
                .iter()
                .map(|s| DocRef::new(*s, DocId::clone(&id)))
                .collect(),
        },
    })
}

fn view_name(v: View) -> &'static str {
    match v {
        View::Full => "full",
        View::Head => "head",
        View::Operative => "operative",
    }
}

/// Примечание к head и operative, когда шапка — первые `HEAD_FALLBACK_CHARS` символов.
fn unmarked_head_note() -> String {
    format!(
        "начало описательной части не размечено: шапкой считаются первые {HEAD_FALLBACK_CHARS} символов."
    )
}

async fn get(inner: Arc<Inner>, input: DecisionInput) -> Result<DecisionOutput, ToolError> {
    let mut notes: Vec<String> = Vec::new();
    let max_chars = match input.max_chars {
        None => MAX_CHARS,
        Some(0) => {
            return Err(ToolError::invalid(format!(
                "max_chars: от 1 до {MAX_CHARS}."
            )));
        }
        Some(n) if n > MAX_CHARS => {
            notes.push(format!(
                "max_chars = {n} больше предела {MAX_CHARS}: показано не больше {MAX_CHARS} символов; продолжение — next_offset."
            ));
            MAX_CHARS
        }
        Some(n) => n,
    };
    // По умолчанию — шапка и резолютивная часть; полный текст только по view=full.
    let view = input.view.unwrap_or_default();
    let offset = input.offset.unwrap_or(0);
    let find = clean(&input.find);
    if view != View::Full && find.is_none() && (input.offset.is_some() || input.max_chars.is_some())
    {
        notes.push(format!(
            "offset и max_chars действуют только с view=full; показан режим {}.",
            view_name(view)
        ));
    }
    let refs = candidates(&input, &mut notes)?;
    let (d, from_cache) = read(&inner, &refs).await?;
    let char_count = d.char_count();

    let mut out_offset = 0;
    let mut text = None;
    let mut gap = None;
    let mut next_offset = None;
    let mut fragments = Vec::new();
    if let Some(needle) = &find {
        fragments = find_fragments(&d.text, needle, FIND_RADIUS, FIND_MAX)
            .into_iter()
            .map(|f| TextFragment {
                offset: f.offset,
                text: f.text,
            })
            .collect();
        if fragments.is_empty() {
            notes.push("в тексте акта совпадений с find нет.".to_string());
        }
    } else {
        match view {
            View::Full => {
                if offset >= char_count {
                    notes.push(format!(
                        "offset = {offset} не меньше длины текста ({char_count} символов): текста с этого места нет."
                    ));
                }
                let (t, n) = slice_chars(&d.text, offset, max_chars);
                out_offset = offset;
                text = Some(t);
                next_offset = n;
            }
            // Начало описательной части не размечено, а резолютив далеко: шапка — первые
            // HEAD_FALLBACK_CHARS символов, как в operative; иначе «шапкой» стал бы весь
            // текст до резолютива.
            View::Head => match d.parts.operative_start {
                Some(start) if start <= d.parts.head_end && start > HEAD_FALLBACK_CHARS => {
                    notes.push(unmarked_head_note());
                    text = Some(slice_chars(&d.text, 0, HEAD_FALLBACK_CHARS).0);
                }
                _ => text = Some(head(&d.text, &d.parts).to_string()),
            },
            View::Operative => {
                let h = head(&d.text, &d.parts);
                text = Some(
                    match (operative(&d.text, &d.parts), d.parts.operative_start) {
                        // Описательной части нет, и резолютив близко к началу: шапка
                        // переходит прямо в резолютив.
                        (Some(_), Some(start))
                            if start <= d.parts.head_end && start <= HEAD_FALLBACK_CHARS =>
                        {
                            d.text.clone()
                        }
                        // Начало описательной части не размечено (нет «УСТАНОВИЛ:»), а
                        // резолютив далеко: шапкой считаются первые HEAD_FALLBACK_CHARS
                        // символов, текст до резолютива — пропуск. Иначе «шапкой» стал бы
                        // весь текст до резолютива, и потолок ответа срезал бы резолютив.
                        (Some(op), Some(start)) if start <= d.parts.head_end => {
                            let (h, _) = slice_chars(&d.text, 0, HEAD_FALLBACK_CHARS);
                            gap = Some(TextGap {
                                start: HEAD_FALLBACK_CHARS,
                                end: start,
                            });
                            notes.push(unmarked_head_note());
                            format!("{h}{GAP}{op}")
                        }
                        (Some(op), start) => {
                            gap = start.map(|end| TextGap {
                                start: d.parts.head_end,
                                end,
                            });
                            format!("{h}{GAP}{op}")
                        }
                        (None, _) => {
                            notes.push(
                                "резолютивная часть не размечена; используйте view=full или find."
                                    .to_string(),
                            );
                            h.to_string()
                        }
                    },
                );
            }
        }
    }

    Ok(DecisionOutput {
        source: SOURCE.to_string(),
        doc_id: d.doc_id,
        section: d.section,
        url: d.url,
        sudact_title: d.sudact_title,
        court: d.court,
        court_canonical: d.court_canonical,
        category: d.category,
        header: d.header,
        char_count,
        view,
        offset: out_offset,
        text,
        gap,
        next_offset,
        fragments,
        related: d.related,
        links: d.links,
        from_cache,
        notes,
        truncated: false,
    })
}
