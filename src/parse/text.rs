//! Текст из HTML: обход узлов, перевод фрагмента в простой текст с учётом
//! блочных элементов, нормализация пробелов, усечение и смещения в символах.
//!
//! Обход дерева — итеративный (явный стек): глубина вложенности чужой страницы
//! не может переполнить стек вызовов.

use scraper::{ElementRef, Html, Node};

/// Узел дерева `scraper` (`ego_tree::NodeRef<Node>`), названный через `ElementRef`,
/// чтобы не тянуть `ego_tree` прямой зависимостью.
pub(crate) type NodeRef<'a> = <ElementRef<'a> as std::ops::Deref>::Target;

/// Элементы, содержимое которых в текст не попадает.
const SKIPPED: &[&str] = &[
    "script", "style", "noscript", "template", "iframe", "svg", "head", "title", "select", "input",
    "button", "textarea", "object", "embed", "img", "map",
];

/// Блочные элементы: перевод строки до и после.
const BLOCKS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "caption",
    "center",
    "dd",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "table",
    "tbody",
    "tfoot",
    "thead",
    "tr",
    "ul",
];

/// Элемент, содержимое которого не является текстом страницы.
pub(crate) fn is_skipped(name: &str) -> bool {
    SKIPPED.contains(&name)
}

pub(crate) fn is_block(name: &str) -> bool {
    BLOCKS.contains(&name)
}

pub(crate) fn is_heading(name: &str) -> bool {
    matches!(name, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

/// Рекламный блок: контейнеры AdFox и баннеры sudact.
pub(crate) fn is_ad(el: &scraper::node::Element) -> bool {
    if el.id().is_some_and(|id| id.starts_with("adfox")) {
        return true;
    }
    el.classes().any(|c| {
        c == "footer_adv"
            || c.starts_with("adv_")
            || c.ends_with("_adv")
            || c.contains("banner")
            || c.contains("adfox")
    })
}

/// Есть ли у элемента класс (с учётом регистра, как в вёрстке сайта).
pub(crate) fn has_class(el: ElementRef<'_>, class: &str) -> bool {
    el.value().classes().any(|c| c == class)
}

/// Что делать с элементом при обходе.
pub(crate) enum Visit {
    /// Обойти содержимое.
    Descend,
    /// Пропустить элемент вместе с содержимым.
    Skip,
    /// Прекратить обход.
    Stop,
}

/// Посетитель обхода дерева.
pub(crate) trait Visitor<'a> {
    /// Прекратить обход перед этим узлом (до `text` и `open`).
    fn halt(&mut self, _node: NodeRef<'a>) -> bool {
        false
    }
    fn text(&mut self, _text: &'a str) {}
    fn open(&mut self, _el: ElementRef<'a>) -> Visit {
        Visit::Descend
    }
    fn close(&mut self, _el: ElementRef<'a>) {}
}

/// Обходит узлы по порядку документа. Возвращает `true`, если посетитель остановил обход.
pub(crate) fn walk<'a, V: Visitor<'a>>(
    roots: impl IntoIterator<Item = NodeRef<'a>>,
    v: &mut V,
) -> bool {
    enum Frame<'a> {
        Open(NodeRef<'a>),
        Close(ElementRef<'a>),
    }
    let mut stack: Vec<Frame<'a>> = Vec::new();
    for root in roots {
        stack.push(Frame::Open(root));
        while let Some(frame) = stack.pop() {
            let node = match frame {
                Frame::Close(el) => {
                    v.close(el);
                    continue;
                }
                Frame::Open(node) => node,
            };
            if v.halt(node) {
                return true;
            }
            let descend = match node.value() {
                Node::Text(t) => {
                    v.text(t);
                    false
                }
                Node::Element(_) => match ElementRef::wrap(node) {
                    Some(el) => match v.open(el) {
                        Visit::Stop => return true,
                        Visit::Skip => false,
                        Visit::Descend => {
                            stack.push(Frame::Close(el));
                            true
                        }
                    },
                    None => false,
                },
                Node::Document | Node::Fragment => true,
                _ => false,
            };
            if descend {
                let children: Vec<NodeRef<'a>> = node.children().collect();
                stack.extend(children.into_iter().rev().map(Frame::Open));
            }
        }
    }
    false
}

/// Накопитель текста: пробелы внутри текстовых узлов схлопываются (как в HTML),
/// переводы строк дают только `<br>` и блочные элементы.
#[derive(Default)]
struct TextBuf {
    out: String,
    pending_space: bool,
    /// Блочные элементы и `<br>` переводят строку; иначе — пробел.
    multiline: bool,
    /// `<pre>` сохраняет строки и пробелы внутри строки (формы и псевдографика
    /// в текстах законодательства); иначе его текст схлопывается, как любой.
    keep_pre: bool,
    /// Глубина открытых `<pre>` при `keep_pre`.
    pre_depth: usize,
    /// Отложенные внутри `<pre>` переводы строк и пробелы: выводятся перед
    /// следующим знаком, в конце `<pre>` отбрасываются (пустой или пробельный
    /// `<pre>` строк не даёт, хвостовых пробелов нет).
    pre_breaks: usize,
    pre_spaces: String,
}

impl TextBuf {
    fn push_text(&mut self, s: &str) {
        if self.pre_depth > 0 {
            self.push_pre(s);
            return;
        }
        for c in s.chars() {
            if c.is_whitespace() {
                self.pending_space = true;
                continue;
            }
            if self.pending_space && !self.out.is_empty() && !self.out.ends_with('\n') {
                self.out.push(' ');
            }
            self.pending_space = false;
            self.out.push(c);
        }
    }

    /// Текст внутри `<pre>`: перевод строки — новая строка, пробелы внутри
    /// строки сохраняются.
    fn push_pre(&mut self, s: &str) {
        for c in s.chars() {
            match c {
                '\n' => {
                    self.pre_breaks += 1;
                    self.pre_spaces.clear();
                }
                '\r' => {}
                '\t' => self.pre_spaces.push('\t'),
                c if c.is_whitespace() => self.pre_spaces.push(' '),
                c => {
                    for _ in 0..self.pre_breaks {
                        self.out.push('\n');
                    }
                    self.pre_breaks = 0;
                    self.out.push_str(&self.pre_spaces);
                    self.pre_spaces.clear();
                    self.out.push(c);
                }
            }
        }
    }

    /// `<br>`: перевод строки.
    fn line_break(&mut self) {
        if self.pre_depth > 0 {
            self.pre_breaks += 1;
            self.pre_spaces.clear();
            return;
        }
        if self.multiline {
            self.out.push('\n');
            self.pending_space = false;
        } else {
            self.pending_space = true;
        }
    }

    /// Граница блока: начать новую строку, если она ещё не начата (соседние блоки
    /// не дают пустых строк, как и в браузере).
    fn block_break(&mut self) {
        if self.pre_depth > 0 {
            if self.pre_breaks == 0 && !self.out.ends_with('\n') {
                self.pre_breaks = 1;
            }
            self.pre_spaces.clear();
            return;
        }
        if self.multiline {
            if !self.out.is_empty() && !self.out.ends_with('\n') {
                self.out.push('\n');
            }
            self.pending_space = false;
        } else {
            self.pending_space = true;
        }
    }
}

impl<'a> Visitor<'a> for TextBuf {
    fn text(&mut self, text: &'a str) {
        self.push_text(text);
    }

    fn open(&mut self, el: ElementRef<'a>) -> Visit {
        let e = el.value();
        let name = e.name();
        if is_skipped(name) || is_ad(e) {
            return Visit::Skip;
        }
        if name == "br" {
            self.line_break();
            return Visit::Skip;
        }
        if is_block(name) {
            self.block_break();
        }
        if name == "pre" && self.keep_pre {
            self.pre_depth += 1;
        }
        Visit::Descend
    }

    fn close(&mut self, el: ElementRef<'a>) {
        let name = el.value().name();
        if name == "pre" && self.pre_depth > 0 {
            self.pre_depth -= 1;
            if self.pre_depth == 0 {
                self.pre_breaks = 0;
                self.pre_spaces.clear();
            }
        }
        if is_block(name) {
            self.block_break();
        } else if matches!(name, "td" | "th") {
            self.pending_space = true;
        }
    }
}

/// Простой текст из последовательности узлов: `<br>` и блоки — переводы строк,
/// строки обрезаны, подряд не больше одной пустой строки; скрипты, стили и реклама
/// отброшены.
pub(crate) fn nodes_to_text<'a>(nodes: impl IntoIterator<Item = NodeRef<'a>>) -> String {
    nodes_to_text_until(nodes, None)
}

/// То же, что [`nodes_to_text`], но обход прекращается на узле `stop` (на любой
/// глубине): ни он, ни всё после него в текст не попадают.
pub(crate) fn nodes_to_text_until<'a>(
    nodes: impl IntoIterator<Item = NodeRef<'a>>,
    stop: Option<NodeRef<'a>>,
) -> String {
    nodes_to_text_filtered(nodes, stop, |_| false)
}

/// То же, что [`nodes_to_text_until`], но элементы, для которых `skip` вернул
/// `true`, пропускаются вместе с содержимым.
pub(crate) fn nodes_to_text_filtered<'a>(
    nodes: impl IntoIterator<Item = NodeRef<'a>>,
    stop: Option<NodeRef<'a>>,
    skip: impl Fn(ElementRef<'_>) -> bool,
) -> String {
    nodes_to_text_with(nodes, stop, skip, false)
}

/// То же, что [`nodes_to_text_filtered`], но `<pre>` сохраняет строки и
/// пробелы внутри строки (формы и псевдографика в текстах законодательства):
/// отступ строки остаётся, хвостовые пробелы срезаются, пустой `<pre>` строк
/// не даёт. Тексты судебных актов так не разбираются.
pub(crate) fn nodes_to_text_keeping_pre<'a>(
    nodes: impl IntoIterator<Item = NodeRef<'a>>,
    stop: Option<NodeRef<'a>>,
    skip: impl Fn(ElementRef<'_>) -> bool,
) -> String {
    nodes_to_text_with(nodes, stop, skip, true)
}

fn nodes_to_text_with<'a>(
    nodes: impl IntoIterator<Item = NodeRef<'a>>,
    stop: Option<NodeRef<'a>>,
    skip: impl Fn(ElementRef<'_>) -> bool,
    keep_pre: bool,
) -> String {
    struct Until<'a, F> {
        buf: TextBuf,
        stop: Option<NodeRef<'a>>,
        skip: F,
    }
    impl<'a, F: Fn(ElementRef<'_>) -> bool> Visitor<'a> for Until<'a, F> {
        fn halt(&mut self, node: NodeRef<'a>) -> bool {
            self.stop == Some(node)
        }
        fn text(&mut self, text: &'a str) {
            self.buf.text(text);
        }
        fn open(&mut self, el: ElementRef<'a>) -> Visit {
            if (self.skip)(el) {
                return Visit::Skip;
            }
            self.buf.open(el)
        }
        fn close(&mut self, el: ElementRef<'a>) {
            self.buf.close(el);
        }
    }
    let mut v = Until {
        buf: TextBuf {
            multiline: true,
            keep_pre,
            ..TextBuf::default()
        },
        stop,
        skip,
    };
    walk(nodes, &mut v);
    // Вне `<pre>` строки не начинаются с пробела: отступ — только у строк `<pre>`.
    normalize_lines_with(&v.buf.out, keep_pre)
}

/// Текст элемента одной строкой: пробелы схлопнуты, скрипты и реклама отброшены.
pub(crate) fn inline_text(el: ElementRef<'_>) -> String {
    inline_text_of([*el])
}

/// Текст узлов одной строкой.
pub(crate) fn inline_text_of<'a>(nodes: impl IntoIterator<Item = NodeRef<'a>>) -> String {
    let mut buf = TextBuf::default();
    walk(nodes, &mut buf);
    buf.out.trim().to_string()
}

/// Текст элемента одной строкой без элементов, для которых `skip` вернул `true`.
pub(crate) fn inline_text_skipping(
    el: ElementRef<'_>,
    skip: impl Fn(ElementRef<'_>) -> bool,
) -> String {
    struct Skipping<F> {
        buf: TextBuf,
        skip: F,
    }
    impl<'a, F: Fn(ElementRef<'_>) -> bool> Visitor<'a> for Skipping<F> {
        fn text(&mut self, text: &'a str) {
            self.buf.text(text);
        }
        fn open(&mut self, el: ElementRef<'a>) -> Visit {
            if (self.skip)(el) {
                return Visit::Skip;
            }
            self.buf.open(el)
        }
        fn close(&mut self, el: ElementRef<'a>) {
            self.buf.close(el);
        }
    }
    let mut v = Skipping {
        buf: TextBuf::default(),
        skip,
    };
    walk([*el], &mut v);
    v.buf.out.trim().to_string()
}

/// Текст элемента одной строкой, если он не длиннее `max_chars` символов.
pub(crate) fn short_inline_text(el: ElementRef<'_>, max_chars: usize) -> Option<String> {
    struct Limited {
        buf: TextBuf,
        max_bytes: usize,
    }
    impl<'a> Visitor<'a> for Limited {
        fn text(&mut self, text: &'a str) {
            self.buf.text(text);
        }
        fn open(&mut self, el: ElementRef<'a>) -> Visit {
            // Байтов не меньше, чем символов: проверка по байтам — дешёвая верхняя оценка.
            if self.buf.out.len() > self.max_bytes {
                return Visit::Stop;
            }
            self.buf.open(el)
        }
        fn close(&mut self, el: ElementRef<'a>) {
            self.buf.close(el);
        }
    }
    let mut v = Limited {
        buf: TextBuf::default(),
        max_bytes: max_chars.saturating_mul(4),
    };
    if walk([*el], &mut v) {
        return None;
    }
    let s = v.buf.out.trim();
    (s.chars().count() <= max_chars).then(|| s.to_string())
}

/// HTML-фрагмент → простой текст: `<br>` и блоки — переводы строк, строки обрезаны,
/// подряд не больше одной пустой строки; скрипты, стили и реклама отброшены.
pub fn html_to_text(html: &str) -> String {
    let frag = Html::parse_fragment(html);
    nodes_to_text([*frag.root_element()])
}

/// Схлопывает любые пробельные символы (включая неразрывный и узкий пробел)
/// в один пробел и обрезает края.
pub fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Обрезает строки, оставляет подряд не больше одной пустой строки, убирает
/// пустые строки в начале и в конце.
pub fn normalize_lines(s: &str) -> String {
    normalize_lines_with(s, false)
}

/// То же, что [`normalize_lines`]; `keep_indent` — у строк срезаются только
/// хвостовые пробелы.
fn normalize_lines_with(s: &str, keep_indent: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank = false;
    for line in s.split('\n') {
        let line = if keep_indent {
            line.trim_end()
        } else {
            line.trim()
        };
        if line.is_empty() {
            blank = !out.is_empty();
            continue;
        }
        if blank {
            out.push_str("\n\n");
        } else if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
        blank = false;
    }
    out
}

/// Первые `max_chars` символов строки (по границе символа).
pub fn truncate_chars(s: &str, max_chars: usize) -> &str {
    &s[..byte_offset(s, max_chars)]
}

/// Первые `max_chars` символов и «…», если строка была длиннее.
pub fn ellipsize(s: &str, max_chars: usize) -> String {
    let cut = truncate_chars(s, max_chars);
    if cut.len() < s.len() {
        format!("{}…", cut.trim_end())
    } else {
        s.to_string()
    }
}

/// Байтовое смещение символа с номером `char_idx` (длина строки, если символов меньше).
pub fn byte_offset(s: &str, char_idx: usize) -> usize {
    s.char_indices().nth(char_idx).map_or(s.len(), |(b, _)| b)
}

/// Номер символа по байтовому смещению (смещение за границей символа — число символов строки).
pub fn char_offset(s: &str, byte: usize) -> usize {
    s.get(..byte).unwrap_or(s).chars().count()
}

/// Свёртка символа для поиска без учёта регистра и «ё»: один символ в один,
/// чтобы смещения в символах совпадали с исходным текстом.
pub(crate) fn fold_char(c: char) -> char {
    // Частый путь при поиске по акту — русские буквы, пробелы и цифры.
    match c {
        'а'..='я' => c,
        'А'..='Я' => char::from_u32(c as u32 + ('а' as u32 - 'А' as u32)).unwrap_or(c),
        'ё' | 'Ё' => 'е',
        ' '..='~' => c.to_ascii_lowercase(),
        _ if c.is_whitespace() => ' ',
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

/// Свёртка строки (см. [`fold_char`]).
pub(crate) fn fold(s: &str) -> String {
    s.chars().map(fold_char).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_fragment_to_text() {
        let html = "\n  Дело № 1<br ><br >\n  РЕШЕНИЕ<br><b><center>ИМЕНЕМ</b></center>текст  с \n пробелами\
                    <script>window.yaContextCb.push(1)</script><div id=\"adfox_1\">AdFox</div>\
                    <p>Абзац</p><br><br><br><br>Конец&#160;текста";
        assert_eq!(
            html_to_text(html),
            "Дело № 1\n\nРЕШЕНИЕ\nИМЕНЕМ\nтекст с пробелами\nАбзац\n\nКонец текста"
        );
    }

    #[test]
    fn pre_is_kept_only_on_request() {
        let html = "<p>До</p><pre>  а   б  \n\n в\n</pre><pre> </pre><pre></pre><p>После</p>";
        // Тексты судебных актов: `<pre>` схлопывается, как раньше.
        assert_eq!(html_to_text(html), "До\nа б в\nПосле");
        let frag = Html::parse_fragment(html);
        assert_eq!(
            nodes_to_text_keeping_pre([*frag.root_element()], None, |_| false),
            "До\n  а   б\n\n в\nПосле"
        );
    }

    #[test]
    fn literal_angle_brackets_stay_text() {
        // Обезличенные адреса на sudact пишутся как «<адрес>» прямо в HTML.
        assert_eq!(
            html_to_text("Московский районный суд <адрес> в составе"),
            "Московский районный суд <адрес> в составе"
        );
    }

    #[test]
    fn whitespace_helpers() {
        assert_eq!(collapse_ws("  a\u{a0}\u{2009}b \n c "), "a b c");
        assert_eq!(normalize_lines("\n\n a \n\n\n\n b\n \n"), "a\n\nb");
        assert_eq!(truncate_chars("привет", 3), "при");
        assert_eq!(truncate_chars("при", 10), "при");
        assert_eq!(ellipsize("привет мир", 7), "привет…");
        assert_eq!(ellipsize("привет", 6), "привет");
    }

    #[test]
    fn offsets_are_in_chars() {
        let s = "ёжик в тумане";
        assert_eq!(byte_offset(s, 1), 2);
        assert_eq!(byte_offset(s, 100), s.len());
        assert_eq!(char_offset(s, 2), 1);
        assert_eq!(char_offset(s, 1), s.chars().count());
        assert_eq!(fold("ЁЖИК\u{a0}В"), "ежик в");
    }

    #[test]
    fn short_text_limit() {
        let doc = Html::parse_fragment("<div><b>Короткий</b> текст</div>");
        let div = doc
            .select(&scraper::Selector::parse("div").unwrap())
            .next()
            .unwrap();
        assert_eq!(
            short_inline_text(div, 20).as_deref(),
            Some("Короткий текст")
        );
        assert_eq!(short_inline_text(div, 5), None);
    }

    #[test]
    fn deep_nesting_does_not_overflow() {
        let html = format!(
            "{}текст{}",
            "<span>".repeat(50_000),
            "</span>".repeat(50_000)
        );
        assert_eq!(html_to_text(&html), "текст");
    }
}
