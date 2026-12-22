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
//!
//! Законодательство (`law`): шапки и резолютива нет — всегда `view=full`
//! окнами; навигация (путь в акте, соседние узлы, практика по статье) — в
//! ответе всегда, оглавление — только с начала текста, а с `find` — пункты,
//! в заголовках которых оно есть (тексты статей главы или кодекса — на их
//! страницах); в пределах [`LAW_TOC_MAX_ITEMS`] пунктов и
//! [`LAW_TOC_MAX_CHARS`] знаков.

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::Inner;
use super::common::{Clock, shown, with_cancel};
use super::markdown::{self, ActText};
use crate::api::{DecisionInput, DecisionOutput, SOURCE, TextFragment, TextGap, View};
use crate::domain::case_number::case_number_in;
use crate::domain::ids::{DocLocator, parse_doc_locator};
use crate::domain::words::{significant_words, stem};
use crate::domain::{
    Decision, DocId, DocRef, ErrorCode, LawNav, LawTocEntry, Priority, Section, ToolError,
    UpstreamError,
};
use crate::export::bundle::act_resource_uri;
use crate::parse::parts::{GAP, HEAD_FALLBACK_CHARS, TextSearch, head, operative, slice_chars};

/// Окно текста по умолчанию и его предел.
pub(crate) const MAX_CHARS: usize = 30_000;

/// Радиус фрагмента вокруг совпадения и их предел.
const FIND_RADIUS: usize = 300;
const FIND_MAX: usize = 10;
/// Порог для разбиения длинной серии совпадений на страницы.
const FIND_PAGE_CHARS: usize = 12_000;

/// Предел оглавления законодательства в ответе: пунктов и знаков (заголовки и
/// ссылки). Оглавление кодекса — сотни пунктов; целиком оно в ресурсе акта.
pub(crate) const LAW_TOC_MAX_ITEMS: usize = 120;
pub(crate) const LAW_TOC_MAX_CHARS: usize = 8_000;

/// Порядок перебора разделов для голого `doc_id`. Законодательства нет:
/// идентификатор суда — не путь акта, а путь распознаётся и без раздела.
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
            // У законодательства свой совет: путь берётся из выдачи или оглавления.
            ErrorCode::NotFound if section != Section::Law => e.with_action(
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
    // Без раздела сначала проверяем кэш всех разделов до первого обращения
    // к сайту. Для точной ссылки достаточно одной проверки внутри чтения.
    if refs.len() > 1
        && let Some(src) = &inner.source
    {
        for r in refs {
            if let Some(d) = src.decision_cached(r).await {
                return Ok((d, true));
            }
        }
    }
    // Раздел, где акт только что был в выдаче, — первым; остальные запасные.
    let known = match (&inner.source, refs) {
        (Some(src), [first, _, ..]) => src.known_section(&first.doc_id).await,
        _ => None,
    };
    let mut ordered: Vec<&DocRef> = refs.iter().collect();
    ordered.sort_by_key(|r| Some(r.section) != known);
    for r in ordered {
        let result = match &inner.source {
            Some(src) => src.decision_with_origin(r, Priority::Interactive).await,
            None => inner
                .upstream
                .decision(r, Priority::Interactive)
                .await
                .map(|d| (d, false)),
        };
        match result {
            Ok(found) => return Ok(found),
            Err(UpstreamError::NotFound) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(not_found(refs))
}

fn not_found(refs: &[DocRef]) -> ToolError {
    match refs {
        // Несуществующий корень сайт отдаёт ответом 404, несуществующий путь
        // под актом — переадресацией на предка: что из них, здесь не известно.
        [one] if one.section == Section::Law => match one.doc_id.as_str().split_once('/') {
            None => ToolError::new(
                ErrorCode::NotFound,
                format!(
                    "Акта с таким путём нет в разделе законодательства sudact: {}.",
                    one.doc_id
                ),
            )
            .with_action("Найдите акт через sudact_search scope=law; проверьте адрес."),
            Some((root, _)) => ToolError::new(
                ErrorCode::NotFound,
                format!(
                    "Узла с таким путём нет в разделе законодательства sudact: {}.",
                    one.doc_id
                ),
            )
            .with_action(format!(
                "Если акт https://sudact.ru/law/{root}/ существует — откройте его и возьмите путь из оглавления; иначе найдите акт через sudact_search scope=law. Путь не строится из номера статьи: суффиксы вроде statia-330_1 — различители сайта."
            )),
        },
        [one] => ToolError::new(
            ErrorCode::NotFound,
            format!(
                "Акта {} нет в разделе {} на sudact.",
                one.doc_id, one.section
            ),
        )
        .with_action(
            "Проверьте ссылку; если раздел неизвестен, передайте только doc_id без section.",
        ),
        _ => {
            // Строчный идентификатор бывает и корнем акта законодательства.
            let law = refs
                .first()
                .and_then(|r| DocId::parse_law(r.doc_id.as_str()))
                .map(|_| " Если это акт законодательства — section=law.")
                .unwrap_or_default();
            ToolError::new(
                ErrorCode::NotFound,
                "Акта с таким doc_id нет ни в одном разделе sudact (regular, arbitral, magistrate, vsrf).",
            )
            .with_action(format!(
                "Проверьте doc_id или передайте полную ссылку на акт.{law}"
            ))
        }
    }
}

/// Где искать акт по разобранной ссылке: раздел из ссылки, из `section` или
/// разделы [`PROBE`] по очереди. Несовпадение `section` с разделом ссылки —
/// примечание в `notes` (берётся раздел из ссылки). Для `section = law` голый
/// идентификатор проверяется как путь акта: идентификатор суда (с прописными
/// буквами) — `invalid_argument`. Общая для `sudact_get_decision` и
/// `sudact_export`.
pub(super) fn locator_refs(
    locator: DocLocator,
    section: Option<Section>,
    notes: &mut Vec<String>,
) -> Result<Vec<DocRef>, ToolError> {
    Ok(match locator {
        DocLocator::Ref(r) => {
            if let Some(s) = section
                && s != r.section
            {
                notes.push(format!(
                    "section = {s} не совпадает с разделом из ссылки ({}); взят раздел из ссылки.",
                    r.section
                ));
            }
            vec![r]
        }
        DocLocator::BareId(id) => match section {
            Some(Section::Law) => {
                let path = DocId::parse_law(id.as_str()).ok_or_else(|| {
                    ToolError::invalid(format!(
                        "{id} — идентификатор судебного акта, а не путь акта законодательства."
                    ))
                    .with_action(
                        "Для section=law передайте путь закона из выдачи sudact_search scope=law или ссылку https://sudact.ru/law/…/.",
                    )
                })?;
                vec![DocRef::new(Section::Law, path)]
            }
            Some(s) => vec![DocRef::new(s, id)],
            None => PROBE
                .iter()
                .map(|s| DocRef::new(*s, DocId::clone(&id)))
                .collect(),
        },
    })
}

/// Вместо ссылки передан номер дела: акт по нему находит другой инструмент.
pub(super) fn case_number_instead(input: &str) -> Option<ToolError> {
    if input.contains("://") || input.to_lowercase().contains("sudact.ru") {
        return None;
    }
    let n = case_number_in(input)?;
    Some(
        ToolError::invalid(format!(
            "«{}» — номер дела, а не ссылка на акт и не doc_id.",
            shown(&n)
        ))
        .with_action(format!(
            "Найдите акты дела: sudact_find_case с case_number = «{}»; в ответе будут их ссылки и doc_id.",
            shown(&n)
        )),
    )
}

/// Какие ссылки пробовать: раздел из ссылки, из параметра или все по очереди.
fn candidates(input: &DecisionInput, notes: &mut Vec<String>) -> Result<Vec<DocRef>, ToolError> {
    let locator = parse_doc_locator(&input.url_or_id).map_err(|e| {
        if let Some(e) = case_number_instead(&input.url_or_id) {
            return ToolError {
                message: format!("url_or_id: {}", e.message),
                ..e
            };
        }
        ToolError::invalid(format!("url_or_id: {e}.")).with_action(
            "Передайте ссылку на акт sudact.ru (https://sudact.ru/раздел/doc/ID/ или https://sudact.ru/law/путь/) или doc_id из выдачи.",
        )
    })?;
    locator_refs(locator, input.section, notes).map_err(|e| ToolError {
        message: format!("url_or_id: {}", e.message),
        ..e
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

/// Сколько слов `find` считается в примечании о пустом поиске.
const FIND_WORDS: usize = 6;

/// Почему `find` ничего не нашёл, если отдельные слова фразы в тексте есть:
/// поиск буквальный, а падеж или порядок слов другой. Число вхождений считается
/// по основам. `None` — в тексте нет ни одного слова: сказать больше нечего.
fn literal_find_note(find: &str, whole_word: bool, text: &str) -> Option<String> {
    let mut stems: Vec<String> = Vec::new();
    for w in significant_words(find) {
        let s = stem(w);
        if stems.len() < FIND_WORDS && !stems.contains(&s) {
            stems.push(s);
        }
    }
    // Основа — начало слова: «иск» внутри «поиск» — не вхождение.
    let folded = text.to_lowercase().replace('ё', "е");
    let words = || {
        folded
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
    };
    let counts: Vec<(String, usize)> = stems
        .into_iter()
        .map(|s| {
            let start = s.to_lowercase().replace('ё', "е");
            let n = words().filter(|w| w.starts_with(&start)).count();
            (s, n)
        })
        .collect();
    let (rarest, _) = counts
        .iter()
        .filter(|(_, n)| *n > 0)
        .min_by_key(|(_, n)| *n)?;
    let listed: Vec<String> = counts
        .iter()
        .map(|(s, n)| format!("«{}» — {n}", shown(s)))
        .collect();
    let whole = if whole_word { " без whole_word" } else { "" };
    Some(format!(
        "в тексте акта совпадений с find нет: фраза ищется буквально, другой падеж или порядок слов — уже не совпадение. Вхождений по основам слов: {}. Повторите с find = «{}»{whole}.",
        listed.join(", "),
        shown(rarest)
    ))
}

async fn get(inner: Arc<Inner>, input: DecisionInput) -> Result<DecisionOutput, ToolError> {
    let mut notes: Vec<String> = Vec::new();
    let offset = input.offset.unwrap_or(0);
    let find = input
        .find
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if input.whole_word && find.is_none() {
        return Err(ToolError::invalid(
            "Для whole_word укажите слово или фразу в find.",
        ));
    }
    let max_chars = match input.max_chars {
        None => MAX_CHARS,
        Some(0) => {
            return Err(ToolError::invalid(format!(
                "max_chars: от 1 до {MAX_CHARS}."
            )));
        }
        Some(_) if find.is_some() => {
            notes.push("max_chars задаёт размер окна с view=full без find. При поиске сервер подбирает размер фрагментов автоматически.".into());
            MAX_CHARS
        }
        Some(n) if n > MAX_CHARS => {
            notes.push(format!(
                "max_chars = {n} больше предела {MAX_CHARS}: показано не больше {MAX_CHARS} символов; продолжение — next_offset."
            ));
            MAX_CHARS
        }
        Some(n) => n,
    };
    let find = find.map(|s| TextSearch::new(s, input.whole_word));
    let mut ref_notes = Vec::new();
    let refs = candidates(&input, &mut ref_notes)?;
    // У законодательства нет шапки и резолютива: всегда текст окнами (full).
    let law = refs.iter().all(|r| r.section == Section::Law);
    let view = if law {
        if find.is_none() && matches!(input.view, Some(View::Head | View::Operative)) {
            notes.push(if offset == 0 {
                "у текста закона нет шапки и резолютивной части: показан текст с начала (view=full)."
                    .to_string()
            } else {
                format!(
                    "у текста закона нет шапки и резолютивной части: показан текст (view=full) с offset = {offset}."
                )
            });
        }
        View::Full
    } else {
        // По умолчанию — шапка и резолютивная часть; полный текст только по view=full.
        input.view.unwrap_or_default()
    };
    if view != View::Full && find.is_none() && (input.offset.is_some() || input.max_chars.is_some())
    {
        notes.push(format!(
            "Без find параметры offset и max_chars действуют только с view=full. Показан режим {}.",
            view_name(view)
        ));
    }
    notes.extend(ref_notes);
    let (d, from_cache) = read(&inner, &refs).await?;
    let char_count = d.char_count();

    let mut out_offset = 0;
    let mut text = None;
    let mut gap = None;
    let mut next_offset = None;
    let mut fragments = Vec::new();
    if let Some(search) = &find {
        out_offset = offset;
        let (page, next) =
            search.fragments(&d.text, offset, FIND_RADIUS, FIND_MAX, FIND_PAGE_CHARS);
        next_offset = next;
        fragments = page
            .into_iter()
            .map(|f| TextFragment {
                offset: f.offset,
                text: f.text,
                match_offset: f.match_offset,
                match_count: f.match_count,
            })
            .collect();
        // У узла с оглавлением своё примечание: find ищет и в оглавлении.
        if fragments.is_empty() && offset > 0 {
            notes.push(format!(
                "С позиции offset = {offset} совпадений с find в тексте нет."
            ));
        } else if fragments.is_empty() && d.law.as_ref().is_none_or(|n| n.contents_total == 0) {
            notes.push(
                input
                    .find
                    .as_deref()
                    .and_then(|f| literal_find_note(f, input.whole_word, &d.text))
                    .unwrap_or_else(|| "в тексте акта совпадений с find нет.".to_string()),
            );
        }
    } else {
        match view {
            View::Full => {
                if law && char_count == 0 && offset == 0 {
                    notes.push("у этого узла нет собственного текста: см. оглавление.".to_string());
                } else if offset >= char_count {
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

    // Оглавление — только с начала текста (иначе оно повторялось бы в каждом
    // окне); с find — только пункты, в заголовках которых оно есть.
    let toc = match &find {
        _ if offset > 0 => Toc::Hidden,
        Some(search) => Toc::Find {
            search,
            in_text: !fragments.is_empty(),
        },
        None => Toc::All,
    };
    let law_nav = d.law.map(|nav| law_output(nav, &d.doc_id, toc, &mut notes));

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
        law: law_nav,
        from_cache,
        notes,
        truncated: false,
    })
}

/// Что показать из оглавления законодательства.
#[derive(Debug, Clone, Copy)]
enum Toc<'a> {
    /// Ничего: окно текста не с начала.
    Hidden,
    /// Всё оглавление в пределах [`trim_toc`].
    All,
    /// Пункты, заголовки которых подходят под запрос; `in_text` — нашлось ли оно
    /// и в собственном тексте узла.
    Find {
        search: &'a TextSearch,
        in_text: bool,
    },
}

/// Навигация законодательства для ответа: путь, соседние узлы и практика —
/// всегда; оглавление — по [`Toc`], урезанное по [`trim_toc`] с примечанием.
/// `contents_total` остаётся числом пунктов на странице.
fn law_output(mut nav: LawNav, doc_id: &DocId, toc: Toc<'_>, notes: &mut Vec<String>) -> LawNav {
    let uri = act_resource_uri(Section::Law, doc_id.as_str());
    let entries = std::mem::take(&mut nav.contents);
    match toc {
        Toc::Hidden => {}
        Toc::All => {
            let (contents, cut) = trim_toc(entries);
            nav.contents = contents;
            if let Some(cut) = cut {
                notes.push(cut_note(cut, nav.contents.len(), nav.contents_total, &uri));
            }
        }
        Toc::Find { search, in_text } => {
            if nav.contents_total == 0 {
                return nav;
            }
            let found: Vec<LawTocEntry> = entries
                .into_iter()
                .filter(|e| search.contains(&e.link.title))
                .collect();
            let total = found.len();
            nav.contents = toc_head(found);
            if total == 0 && !in_text {
                notes.push("в тексте узла и в заголовках оглавления совпадений с find нет.".into());
            } else if nav.contents.len() < total {
                notes.push(format!(
                    "совпадения в оглавлении: {total}; показаны первые {}, полное оглавление — в ресурсе {uri}.",
                    nav.contents.len()
                ));
            } else if total > 0 {
                notes.push(format!("совпадения в оглавлении: {total}."));
            }
            if !in_text {
                notes.push(
                    "find ищет в собственном тексте узла (у главы и раздела это заголовок, у кодекса — вводные строки) и в заголовках оглавления; тексты статей — на их страницах."
                        .into(),
                );
            }
        }
    }
    nav
}

/// Примечание об урезанном оглавлении: что убрано и где остальное.
fn cut_note(cut: TocCut, shown: usize, total: usize, uri: &str) -> String {
    match cut {
        TocCut::Leaves(dropped) => format!(
            "оглавление сокращено: показано {shown} из {total} пунктов{}; откройте пункт оглавления по ссылке, чтобы увидеть вложенные. Полное оглавление — в ресурсе {uri}.",
            dropped.clause()
        ),
        TocCut::Depth(depth, dropped) => format!(
            "оглавление сокращено: показано {shown} из {total} пунктов{}, до уровня {depth}; откройте пункт по ссылке, чтобы увидеть вложенные. Полное оглавление — в ресурсе {uri}.",
            dropped.clause()
        ),
        TocCut::Head => format!(
            "оглавление сокращено: показаны первые {shown} из {total} пунктов; остальные — в ресурсе {uri} или переходом «→ Вперёд» от последнего показанного."
        ),
    }
}

/// Убранные листья оглавления: сколько всего и сколько из них статей.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Dropped {
    leaves: usize,
    articles: usize,
}

impl Dropped {
    fn of(leaves: &[LawTocEntry]) -> Dropped {
        Dropped {
            leaves: leaves.len(),
            articles: leaves.iter().filter(|e| is_article(e)).count(),
        }
    }

    /// «, без пунктов без вложений (статей)»: «статей» — только если среди
    /// убранных листьев есть статьи.
    fn clause(self) -> &'static str {
        if self.leaves == 0 {
            ""
        } else if self.articles == self.leaves {
            ", без пунктов без вложений (статей)"
        } else if self.articles > 0 {
            ", без пунктов без вложений (статей и т. п.)"
        } else {
            ", без пунктов без вложений"
        }
    }
}

/// Пункт — статья: последний сегмент пути `statia-…`.
fn is_article(e: &LawTocEntry) -> bool {
    e.link
        .doc_id
        .as_str()
        .rsplit('/')
        .next()
        .is_some_and(|s| s.starts_with("statia-"))
}

/// Как урезано оглавление.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TocCut {
    /// Без листьев (статей и других узлов без вложенных пунктов).
    Leaves(Dropped),
    /// Без листьев (если были) и без структурных узлов глубже уровня.
    Depth(u8, Dropped),
    /// Только начало списка: плоский список листьев или не влез и уровень 1.
    Head,
}

/// Знаков в пунктах оглавления: заголовки и ссылки.
fn toc_chars(entries: &[LawTocEntry]) -> usize {
    entries
        .iter()
        .map(|e| e.link.title.chars().count() + e.link.url.chars().count())
        .sum()
}

fn toc_fits(entries: &[LawTocEntry]) -> bool {
    entries.len() <= LAW_TOC_MAX_ITEMS && toc_chars(entries) <= LAW_TOC_MAX_CHARS
}

/// Начало списка в пределах.
fn toc_head(mut entries: Vec<LawTocEntry>) -> Vec<LawTocEntry> {
    let mut chars = 0;
    let mut keep = 0;
    for e in entries.iter().take(LAW_TOC_MAX_ITEMS) {
        chars += e.link.title.chars().count() + e.link.url.chars().count();
        if chars > LAW_TOC_MAX_CHARS {
            break;
        }
        keep += 1;
    }
    entries.truncate(keep);
    entries
}

/// Оглавление в пределах [`LAW_TOC_MAX_ITEMS`] и [`LAW_TOC_MAX_CHARS`]:
/// сначала без листьев (по уровню их не отделить: статьи кодекса стоят на
/// разных уровнях), затем без самых глубоких уровней структурных узлов;
/// плоский список и не влезший уровень 1 — только начало. `None` — урезать
/// не пришлось.
fn trim_toc(entries: Vec<LawTocEntry>) -> (Vec<LawTocEntry>, Option<TocCut>) {
    if toc_fits(&entries) {
        return (entries, None);
    }
    let (structural, leaves): (Vec<LawTocEntry>, Vec<LawTocEntry>) =
        entries.into_iter().partition(|e| e.has_children);
    if structural.is_empty() {
        return (toc_head(leaves), Some(TocCut::Head));
    }
    let dropped = Dropped::of(&leaves);
    if toc_fits(&structural) {
        return (structural, Some(TocCut::Leaves(dropped)));
    }
    let deepest = structural.iter().map(|e| e.level).max().unwrap_or(1);
    for depth in (1..deepest).rev() {
        let kept: Vec<LawTocEntry> = structural
            .iter()
            .filter(|e| e.level <= depth)
            .cloned()
            .collect();
        if kept.is_empty() {
            break;
        }
        if toc_fits(&kept) {
            return (kept, Some(TocCut::Depth(depth, dropped)));
        }
        if depth == 1 {
            return (toc_head(kept), Some(TocCut::Head));
        }
    }
    (toc_head(structural), Some(TocCut::Head))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::LawLink;

    fn entry(path: &str, level: u8, has_children: bool) -> LawTocEntry {
        let doc_id = DocId::parse_law(path).unwrap();
        LawTocEntry {
            link: LawLink {
                url: crate::domain::ids::doc_url(Section::Law, &doc_id),
                title: format!("Пункт {path}"),
                doc_id,
            },
            level,
            has_children,
        }
    }

    /// Кодекс: разделы (1) → главы (2) → статьи (3), `chapters` глав по
    /// `articles` статей в каждом из `sections` разделов.
    fn code(sections: usize, chapters: usize, articles: usize) -> Vec<LawTocEntry> {
        let mut v = Vec::new();
        for r in 0..sections {
            v.push(entry(&format!("k/r-{r}"), 1, true));
            for g in 0..chapters {
                v.push(entry(&format!("k/r-{r}/g-{g}"), 2, true));
                for a in 0..articles {
                    v.push(entry(&format!("k/r-{r}/g-{g}/statia-{a}"), 3, false));
                }
            }
        }
        v
    }

    fn nav(contents: Vec<LawTocEntry>) -> LawNav {
        LawNav {
            contents_total: contents.len(),
            contents,
            ..LawNav::default()
        }
    }

    /// Примечание `law_output` для всего оглавления узла `k`.
    fn all_note(contents: Vec<LawTocEntry>) -> (usize, String) {
        let mut notes = Vec::new();
        let id = DocId::parse_law("k").unwrap();
        let out = law_output(nav(contents), &id, Toc::All, &mut notes);
        assert_eq!(notes.len(), 1, "{notes:?}");
        (out.contents.len(), notes.remove(0))
    }

    #[test]
    fn small_toc_is_kept() {
        let v = code(2, 3, 4);
        let (got, cut) = trim_toc(v.clone());
        assert_eq!((got, cut), (v, None));
    }

    #[test]
    fn leaves_go_first_then_deep_levels() {
        // 4 × (1 + 10 × (1 + 10)) = 444 пункта: без статей — 44, влезают.
        let (got, cut) = trim_toc(code(4, 10, 10));
        let dropped = Dropped {
            leaves: 400,
            articles: 400,
        };
        assert_eq!(cut, Some(TocCut::Leaves(dropped)));
        assert_eq!(got.len(), 44);
        assert!(got.iter().all(|e| e.has_children));
        assert!(toc_fits(&got));

        // 20 разделов по 10 глав: структурных 220 — остаются разделы.
        let (got, cut) = trim_toc(code(20, 10, 2));
        let dropped = Dropped {
            leaves: 400,
            articles: 400,
        };
        assert_eq!(cut, Some(TocCut::Depth(1, dropped)));
        assert_eq!(got.len(), 20);
        assert!(got.iter().all(|e| e.level == 1));
    }

    #[test]
    fn only_leaves_keep_the_head() {
        let v: Vec<LawTocEntry> = (0..300)
            .map(|i| entry(&format!("akt/statia-{i}"), 1, false))
            .collect();
        let (got, cut) = trim_toc(v.clone());
        assert_eq!(cut, Some(TocCut::Head));
        assert!(!got.is_empty() && toc_fits(&got));
        assert_eq!(got[..], v[..got.len()]);
    }

    #[test]
    fn contents_only_at_the_start() {
        let nav = LawNav {
            contents_total: 444,
            contents: code(4, 10, 10),
            ..LawNav::default()
        };
        let id = DocId::parse_law("k").unwrap();
        let mut notes = Vec::new();
        let out = law_output(nav.clone(), &id, Toc::Hidden, &mut notes);
        assert!(out.contents.is_empty() && notes.is_empty());
        assert_eq!(out.contents_total, 444);

        let out = law_output(nav, &id, Toc::All, &mut notes);
        assert_eq!(out.contents.len(), 44);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("sudact://act/law/k"), "{}", notes[0]);
    }

    /// Примечание об урезании — по виду: без листьев (статей или нет), до
    /// уровня, только начало списка. Совета «откройте главу или раздел» нет.
    #[test]
    fn cut_notes_name_what_was_dropped() {
        let (shown, note) = all_note(code(4, 10, 10));
        assert_eq!(
            note,
            format!(
                "оглавление сокращено: показано {shown} из 444 пунктов, без пунктов без вложений \
                 (статей); откройте пункт оглавления по ссылке, чтобы увидеть вложенные. Полное \
                 оглавление — в ресурсе sudact://act/law/k."
            )
        );

        // Листья — пункты приложения, не статьи: слова «статей» нет.
        let mut v = Vec::new();
        for r in 0..30 {
            v.push(entry(&format!("k/prilozhenie-{r}"), 1, true));
            for p in 0..5 {
                v.push(entry(&format!("k/prilozhenie-{r}/punkt-{p}"), 2, false));
            }
        }
        let (_, note) = all_note(v.clone());
        assert!(
            note.contains("пунктов, без пунктов без вложений; откройте пункт оглавления"),
            "{note}"
        );
        // Статьи и пункты вперемешку.
        v.push(entry("k/prilozhenie-0/statia-1", 2, false));
        let (_, note) = all_note(v);
        assert!(
            note.contains("без пунктов без вложений (статей и т. п.);"),
            "{note}"
        );

        // Листьев нет, структурные узлы не влезают: только уровень.
        let mut v = Vec::new();
        for r in 0..40 {
            v.push(entry(&format!("k/r-{r}"), 1, true));
            for g in 0..3 {
                v.push(entry(&format!("k/r-{r}/glava-{g}"), 2, true));
            }
        }
        let (shown, note) = all_note(v);
        assert_eq!(shown, 40);
        assert_eq!(
            note,
            "оглавление сокращено: показано 40 из 160 пунктов, до уровня 1; откройте пункт по \
             ссылке, чтобы увидеть вложенные. Полное оглавление — в ресурсе sudact://act/law/k."
        );

        // Плоский список статей (глава КоАП): только начало и «→ Вперёд».
        let v: Vec<LawTocEntry> = (0..300)
            .map(|i| entry(&format!("k/statia-{i}"), 1, false))
            .collect();
        let (shown, note) = all_note(v);
        assert_eq!(
            note,
            format!(
                "оглавление сокращено: показаны первые {shown} из 300 пунктов; остальные — в \
                 ресурсе sudact://act/law/k или переходом «→ Вперёд» от последнего показанного."
            )
        );

        // Не влез и уровень 1: тоже только начало.
        let v: Vec<LawTocEntry> = (0..300)
            .flat_map(|r| {
                [
                    entry(&format!("k/r-{r}"), 1, true),
                    entry(&format!("k/r-{r}/g"), 2, true),
                ]
            })
            .collect();
        let (shown, note) = all_note(v);
        assert!(shown <= LAW_TOC_MAX_ITEMS);
        assert!(
            note.starts_with(&format!(
                "оглавление сокращено: показаны первые {shown} из 600 пунктов; остальные"
            )),
            "{note}"
        );
        assert!(!note.contains("главу или раздел"), "{note}");
    }

    /// find на узле с оглавлением: совпавшие пункты и примечание, что find
    /// ищет только в тексте узла и в заголовках.
    #[test]
    fn find_matches_contents_titles() {
        let mut v = code(2, 2, 2);
        v[3].link.title = "Статья 1. ЗАЛОГ   вещей".into();
        v[5].link.title = "Глава 2. Залоговые права".into();
        let id = DocId::parse_law("k").unwrap();
        let mut notes = Vec::new();
        let out = law_output(
            nav(v.clone()),
            &id,
            Toc::Find {
                search: &TextSearch::new("залог  вещей", false),
                in_text: false,
            },
            &mut notes,
        );
        assert_eq!(out.contents, vec![v[3].clone()]);
        assert_eq!(out.contents_total, v.len());
        assert_eq!(notes[0], "совпадения в оглавлении: 1.");
        assert!(
            notes[1].starts_with("find ищет в собственном тексте узла"),
            "{notes:?}"
        );

        let mut notes = Vec::new();
        let out = law_output(
            nav(v.clone()),
            &id,
            Toc::Find {
                search: &TextSearch::new("залог", false),
                in_text: true,
            },
            &mut notes,
        );
        assert_eq!(out.contents.len(), 2);
        assert_eq!(notes, ["совпадения в оглавлении: 2."]);

        let mut notes = Vec::new();
        let out = law_output(
            nav(v),
            &id,
            Toc::Find {
                search: &TextSearch::new("ипотека", false),
                in_text: false,
            },
            &mut notes,
        );
        assert!(out.contents.is_empty());
        assert_eq!(notes.len(), 2);
        assert_eq!(
            notes[0],
            "в тексте узла и в заголовках оглавления совпадений с find нет."
        );

        // Совпадений больше предела: начало списка в тех же пределах.
        let mut notes = Vec::new();
        let out = law_output(
            nav(code(4, 10, 10)),
            &id,
            Toc::Find {
                search: &TextSearch::new("пункт", false),
                in_text: true,
            },
            &mut notes,
        );
        let shown = out.contents.len();
        assert!(0 < shown && toc_fits(&out.contents), "{shown}");
        assert_eq!(out.contents_total, 444);
        assert_eq!(
            notes,
            [format!(
                "совпадения в оглавлении: 444; показаны первые {shown}, полное оглавление — в ресурсе sudact://act/law/k."
            )]
        );
    }
}
