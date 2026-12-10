//! Адреса sudact. Строятся только здесь и только из типизированных значений
//! (architecture.md, 5.6): раздел — из перечисления, идентификаторы — по шаблону,
//! параметры — кодированием формы. Запросов по произвольным адресам нет.

use anyhow::{Context, ensure};
use url::Url;
use url::form_urlencoded::Serializer;

use crate::domain::ids::doc_url_at;
use crate::domain::{DocRef, EntityRef, Section};

/// Страница сайта, которую можно запросить как HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageTarget {
    /// Страница акта `/раздел/doc/<id>/`, у законодательства — `/law/<путь>/`.
    Doc(DocRef),
    /// Список актов судьи `/раздел/judge/<id>/`, страница с 1.
    /// Сегмент адреса задаёт вариант, а не `judge.kind`.
    Judge { judge: EntityRef, page: u32 },
    /// Страница суда `/раздел/court/<id>/`. Сегмент адреса задаёт вариант.
    Court(EntityRef),
    /// Страница раздела `/раздел/`: форма поиска и справочники.
    Landing(Section),
}

/// Вид автодополнения сайта.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AutocompleteKind {
    /// Статья закона: `/autocomplete/<раздел>/lawchunkinfo/`.
    Article,
    /// Фамилия судьи: `/autocomplete/<раздел>/judge/`.
    Judge,
    /// Название суда: `/autocomplete/<раздел>/court/`. Фильтр суда сайт принимает
    /// только в этом виде («9 ААС (Девятый арбитражный апелляционный суд)»).
    Court,
}

impl AutocompleteKind {
    fn segment(self) -> &'static str {
        match self {
            AutocompleteKind::Article => "lawchunkinfo",
            AutocompleteKind::Judge => "judge",
            AutocompleteKind::Court => "court",
        }
    }
}

/// Вид запроса: поле `kind` журнала и ключ последнего класса ответа в состоянии.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum RequestKind {
    DocAjax,
    Doc,
    Judge,
    Court,
    Autocomplete,
    Landing,
    Sync,
}

impl RequestKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            RequestKind::DocAjax => "doc_ajax",
            RequestKind::Doc => "doc",
            RequestKind::Judge => "judge",
            RequestKind::Court => "court",
            RequestKind::Autocomplete => "autocomplete",
            RequestKind::Landing => "landing",
            RequestKind::Sync => "sync",
        }
    }
}

/// Кодирование пар как `application/x-www-form-urlencoded` (пробел → `+`),
/// так же, как браузер отправляет форму поиска.
pub(crate) fn form_encode<'a, I>(pairs: I) -> String
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    Serializer::new(String::new()).extend_pairs(pairs).finish()
}

/// Пары `SearchRequest::query_pairs` в виде строки запроса.
pub(crate) fn encode_pairs(pairs: &[(String, String)]) -> String {
    form_encode(pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
}

/// Базовый адрес и построение адресов от него.
#[derive(Debug, Clone)]
pub(crate) struct Endpoints {
    /// Без завершающей косой черты.
    base: String,
    /// Хост базового адреса в нижнем регистре: перенаправления — только на него.
    host: String,
    /// Базовый адрес по `https`: перенаправления — только на `https`.
    https: bool,
}

impl Endpoints {
    pub(crate) fn new(base_url: &str) -> anyhow::Result<Self> {
        let url = Url::parse(base_url.trim())
            .with_context(|| format!("некорректный адрес sudact: {base_url}"))?;
        ensure!(
            matches!(url.scheme(), "http" | "https"),
            "адрес sudact должен начинаться с http:// или https://"
        );
        ensure!(
            url.query().is_none() && url.fragment().is_none(),
            "в адресе sudact не должно быть параметров"
        );
        let host = url
            .host_str()
            .context("в адресе sudact нет хоста")?
            .to_ascii_lowercase();
        Ok(Endpoints {
            base: url.as_str().trim_end_matches('/').to_string(),
            host,
            https: url.scheme() == "https",
        })
    }

    pub(crate) fn base(&self) -> &str {
        &self.base
    }

    pub(crate) fn host(&self) -> &str {
        &self.host
    }

    pub(crate) fn is_https(&self) -> bool {
        self.https
    }

    fn with_query(path: String, query: &str) -> String {
        if query.is_empty() {
            path
        } else {
            format!("{path}?{query}")
        }
    }

    /// `{base}/{section}/doc_ajax/?{pairs}&_={stamp}` — `stamp` свой у каждого опроса.
    pub(crate) fn doc_ajax(&self, section: Section, query: &str, stamp: u64) -> String {
        let stamp = format!("_={stamp}");
        let query = if query.is_empty() {
            stamp
        } else {
            format!("{query}&{stamp}")
        };
        format!("{}/{}/doc_ajax/?{query}", self.base, section.as_str())
    }

    /// Страница поиска, с которой браузер вызывает `doc_ajax`: значение `Referer`.
    pub(crate) fn search_referer(&self, section: Section, query: &str) -> String {
        Self::with_query(format!("{}/{}/doc/", self.base, section.as_str()), query)
    }

    /// Запасной синхронный путь `{base}/{section}/?{pairs}`.
    pub(crate) fn sync(&self, section: Section, query: &str) -> String {
        Self::with_query(format!("{}/{}/", self.base, section.as_str()), query)
    }

    /// Адрес HTML-страницы, её вид и раздел.
    pub(crate) fn page(&self, target: &PageTarget) -> (RequestKind, Section, String) {
        let base = &self.base;
        match target {
            PageTarget::Doc(doc) => (
                RequestKind::Doc,
                doc.section,
                doc_url_at(base, doc.section, &doc.doc_id),
            ),
            PageTarget::Judge { judge, page } => {
                let path = format!(
                    "{base}/{}/judge/{}/",
                    judge.section.as_str(),
                    judge.id.as_str()
                );
                let url = if *page > 1 {
                    format!("{path}?page={page}")
                } else {
                    path
                };
                (RequestKind::Judge, judge.section, url)
            }
            PageTarget::Court(court) => (
                RequestKind::Court,
                court.section,
                format!(
                    "{base}/{}/court/{}/",
                    court.section.as_str(),
                    court.id.as_str()
                ),
            ),
            PageTarget::Landing(section) => (
                RequestKind::Landing,
                *section,
                format!("{base}/{}/", section.as_str()),
            ),
        }
    }

    /// `{base}/autocomplete/{section}/{lawchunkinfo|judge}/?term=…&{extra}`.
    pub(crate) fn autocomplete(
        &self,
        section: Section,
        kind: AutocompleteKind,
        term: &str,
        extra: &[(String, String)],
    ) -> String {
        let pairs = std::iter::once(("term", term))
            .chain(extra.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        format!(
            "{}/autocomplete/{}/{}/?{}",
            self.base,
            section.as_str(),
            kind.segment(),
            form_encode(pairs)
        )
    }
}

/// Можно ли следовать перенаправлению: только http(s), только на хост базового
/// адреса (или его вариант с `www.` / без него) и, если базовый адрес по
/// `https`, только на `https`. Переход на `http` раскрыл бы текст запроса в
/// адресе и в заголовке `Referer`, а ответ по нему некому проверить.
pub(crate) fn redirect_allowed(base_host: &str, base_https: bool, target: &Url) -> bool {
    match target.scheme() {
        "https" => {}
        "http" if !base_https => {}
        _ => return false,
    }
    let Some(host) = target.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == base_host
        || host.strip_prefix("www.") == Some(base_host)
        || base_host.strip_prefix("www.") == Some(host.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{DocId, EntityId, EntityKind, SearchRequest, SiteQuery};

    fn ep() -> Endpoints {
        Endpoints::new("https://sudact.ru/").unwrap()
    }

    fn entity(kind: EntityKind, id: &str) -> EntityRef {
        EntityRef {
            section: Section::Regular,
            kind,
            id: EntityId::parse(id).unwrap(),
        }
    }

    #[test]
    fn base_is_validated() {
        assert_eq!(ep().base(), "https://sudact.ru");
        assert_eq!(ep().host(), "sudact.ru");
        assert!(Endpoints::new("ftp://sudact.ru").is_err());
        assert!(Endpoints::new("не адрес").is_err());
        assert!(Endpoints::new("https://sudact.ru/?x=1").is_err());
        let local = Endpoints::new("http://127.0.0.1:8080").unwrap();
        assert_eq!(local.base(), "http://127.0.0.1:8080");
        assert_eq!(local.host(), "127.0.0.1");
    }

    #[test]
    fn cyrillic_is_form_encoded() {
        let q = SiteQuery {
            text: Some("снижение неустойки".into()),
            case_number: Some("А60-5533/2025".into()),
            area: Some("1011".into()),
            ..Default::default()
        };
        let req = SearchRequest::new(Section::Regular, q, 2);
        let query = encode_pairs(&req.query_pairs());
        assert_eq!(
            query,
            "regular-txt=%D1%81%D0%BD%D0%B8%D0%B6%D0%B5%D0%BD%D0%B8%D0%B5+%D0%BD%D0%B5%D1%83%D1%81%D1%82%D0%BE%D0%B9%D0%BA%D0%B8\
             &regular-case_doc=%D0%9060-5533%2F2025&regular-area=1011&page=2"
        );
        assert_eq!(
            ep().doc_ajax(Section::Regular, &query, 1_796_000_000_000),
            format!("https://sudact.ru/regular/doc_ajax/?{query}&_=1796000000000")
        );
        assert_eq!(
            ep().search_referer(Section::Regular, &query),
            format!("https://sudact.ru/regular/doc/?{query}")
        );
        assert_eq!(
            ep().sync(Section::Regular, &query),
            format!("https://sudact.ru/regular/?{query}")
        );
    }

    #[test]
    fn empty_query_has_no_dangling_separator() {
        assert_eq!(
            ep().doc_ajax(Section::Vsrf, "", 5),
            "https://sudact.ru/vsrf/doc_ajax/?_=5"
        );
        assert_eq!(
            ep().search_referer(Section::Vsrf, ""),
            "https://sudact.ru/vsrf/doc/"
        );
        assert_eq!(ep().sync(Section::Vsrf, ""), "https://sudact.ru/vsrf/");
    }

    #[test]
    fn page_targets() {
        let doc = DocRef::new(Section::Arbitral, DocId::parse("Xvp5mILFKRHb").unwrap());
        assert_eq!(
            ep().page(&PageTarget::Doc(doc)),
            (
                RequestKind::Doc,
                Section::Arbitral,
                "https://sudact.ru/arbitral/doc/Xvp5mILFKRHb/".to_string()
            )
        );
        // Законодательство: путь с одной косой в конце, без `/doc/`.
        for path in [
            "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/statia-330",
            "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-3_2/1_3/statia-334.1",
        ] {
            let law = DocRef::new(Section::Law, DocId::parse_law(path).unwrap());
            let local = Endpoints::new("http://127.0.0.1:8080").unwrap();
            assert_eq!(
                local.page(&PageTarget::Doc(law)),
                (
                    RequestKind::Doc,
                    Section::Law,
                    format!("http://127.0.0.1:8080/law/{path}/")
                )
            );
        }
        let judge = entity(EntityKind::Judge, "JrU1fRRNMwrt");
        let first = PageTarget::Judge {
            judge: judge.clone(),
            page: 1,
        };
        assert_eq!(
            ep().page(&first).2,
            "https://sudact.ru/regular/judge/JrU1fRRNMwrt/"
        );
        let second = PageTarget::Judge { judge, page: 2 };
        assert_eq!(ep().page(&second).0, RequestKind::Judge);
        assert_eq!(
            ep().page(&second).2,
            "https://sudact.ru/regular/judge/JrU1fRRNMwrt/?page=2"
        );
        let court = entity(EntityKind::Court, "I2RANpIcphUR");
        assert_eq!(
            ep().page(&PageTarget::Court(court)).2,
            "https://sudact.ru/regular/court/I2RANpIcphUR/"
        );
        assert_eq!(
            ep().page(&PageTarget::Landing(Section::Magistrate)),
            (
                RequestKind::Landing,
                Section::Magistrate,
                "https://sudact.ru/magistrate/".to_string()
            )
        );
    }

    #[test]
    fn autocomplete_urls() {
        assert_eq!(
            ep().autocomplete(Section::Regular, AutocompleteKind::Article, "333 ГК", &[]),
            "https://sudact.ru/autocomplete/regular/lawchunkinfo/?term=333+%D0%93%D0%9A"
        );
        let extra = vec![
            ("regular-area".to_string(), "1011".to_string()),
            ("regular-court".to_string(), "Суд & Ко".to_string()),
        ];
        assert_eq!(
            ep().autocomplete(Section::Regular, AutocompleteKind::Judge, "Иванов", &extra),
            "https://sudact.ru/autocomplete/regular/judge/?term=%D0%98%D0%B2%D0%B0%D0%BD%D0%BE%D0%B2\
             &regular-area=1011&regular-court=%D0%A1%D1%83%D0%B4+%26+%D0%9A%D0%BE"
        );
        assert_eq!(
            ep().autocomplete(Section::Arbitral, AutocompleteKind::Court, "9 ААС", &[]),
            "https://sudact.ru/autocomplete/arbitral/court/?term=9+%D0%90%D0%90%D0%A1"
        );
    }

    #[test]
    fn redirects_stay_on_host() {
        let ok = |u: &str| redirect_allowed("sudact.ru", true, &Url::parse(u).unwrap());
        assert!(ok("https://sudact.ru/regular/doc/abcdef/"));
        assert!(ok("https://www.sudact.ru/regular/"));
        assert!(ok("https://SUDACT.ru/"));
        assert!(!ok("https://evil.example/regular/"));
        assert!(!ok("https://sudact.ru.evil.example/"));
        assert!(!ok("https://notsudact.ru/"));
        assert!(!ok("ftp://sudact.ru/"));
        assert!(redirect_allowed(
            "www.sudact.ru",
            true,
            &Url::parse("https://sudact.ru/").unwrap()
        ));
    }

    #[test]
    fn redirects_never_downgrade_to_http() {
        let from_https = |u: &str| redirect_allowed("sudact.ru", true, &Url::parse(u).unwrap());
        assert!(!from_https("http://sudact.ru/regular/"));
        assert!(!from_https(
            "http://sudact.ru/regular/doc_ajax/?regular-txt=%D0%90"
        ));
        assert!(!from_https("http://www.sudact.ru/"));
        // Базовый адрес по http (подставной сервер в тестах): http и https можно.
        let from_http = |u: &str| redirect_allowed("127.0.0.1", false, &Url::parse(u).unwrap());
        assert!(from_http("http://127.0.0.1:8080/regular/"));
        assert!(from_http("https://127.0.0.1/regular/"));
        assert!(!from_http("http://localhost:8080/regular/"));
        assert!(ep().is_https());
        assert!(!Endpoints::new("http://127.0.0.1:8080").unwrap().is_https());
    }

    #[test]
    fn kinds_have_log_names() {
        let names: Vec<_> = [
            RequestKind::DocAjax,
            RequestKind::Doc,
            RequestKind::Judge,
            RequestKind::Court,
            RequestKind::Autocomplete,
            RequestKind::Landing,
            RequestKind::Sync,
        ]
        .iter()
        .map(|k| k.as_str())
        .collect();
        assert_eq!(
            names,
            [
                "doc_ajax",
                "doc",
                "judge",
                "court",
                "autocomplete",
                "landing",
                "sync"
            ]
        );
    }
}
