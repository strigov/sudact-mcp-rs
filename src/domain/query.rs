//! Запрос поиска на уровне сайта: значения фильтров уже приведены к кодам раздела.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::dates::site_date;
use super::section::{FilterKind, Section};

/// Параметры поиска в одном разделе. Регион и инстанция — коды справочника
/// именно этого раздела (у мировых судей коды регионов другие).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SiteQuery {
    pub text: Option<String>,
    pub case_number: Option<String>,
    /// Статья закона в каноническом виде автодополнения сайта.
    pub article: Option<String>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    /// Код региона (у арбитража — округа).
    pub area: Option<String>,
    pub court: Option<String>,
    pub judge: Option<String>,
    /// Код инстанции (`workflow_stage`).
    pub instance: Option<String>,
}

impl SiteQuery {
    /// Какие фильтры заданы (непустые).
    pub fn filters_set(&self) -> Vec<FilterKind> {
        let mut v = Vec::new();
        let mut push = |set: bool, k| {
            if set {
                v.push(k)
            }
        };
        let has = |o: &Option<String>| o.as_ref().is_some_and(|s| !s.trim().is_empty());
        push(has(&self.text), FilterKind::Text);
        push(has(&self.case_number), FilterKind::CaseNumber);
        push(has(&self.article), FilterKind::Article);
        push(self.date_from.is_some(), FilterKind::DateFrom);
        push(self.date_to.is_some(), FilterKind::DateTo);
        push(has(&self.area), FilterKind::Area);
        push(has(&self.court), FilterKind::Court);
        push(has(&self.judge), FilterKind::Judge);
        push(has(&self.instance), FilterKind::Instance);
        v
    }

    /// Фильтры, которые раздел не поддерживает.
    pub fn unsupported_in(&self, section: Section) -> Vec<FilterKind> {
        self.filters_set()
            .into_iter()
            .filter(|f| !section.supports(*f))
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.filters_set().is_empty()
    }
}

/// Запрос одной страницы выдачи.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SearchRequest {
    pub section: Section,
    pub query: SiteQuery,
    /// Номер страницы, с 1.
    pub page: u32,
}

impl SearchRequest {
    pub fn new(section: Section, query: SiteQuery, page: u32) -> Self {
        SearchRequest {
            section,
            query,
            page: page.max(1),
        }
    }

    /// Пары параметров запроса в порядке формы сайта. Неподдержанные разделом
    /// фильтры сюда не попадают — их отсев (и пропуск раздела) делает вызывающий.
    pub fn query_pairs(&self) -> Vec<(String, String)> {
        let s = self.section;
        let q = &self.query;
        let mut v: Vec<(String, String)> = Vec::new();
        let mut add = |k: FilterKind, val: Option<String>| {
            if let Some(val) = val {
                let val = val.trim().to_string();
                if !val.is_empty() && s.supports(k) {
                    v.push((s.param_name(k), val));
                }
            }
        };
        add(FilterKind::Text, q.text.clone());
        add(FilterKind::CaseNumber, q.case_number.clone());
        add(FilterKind::Article, q.article.clone());
        add(FilterKind::DateFrom, q.date_from.map(site_date));
        add(FilterKind::DateTo, q.date_to.map(site_date));
        add(FilterKind::Instance, q.instance.clone());
        add(FilterKind::Area, q.area.clone());
        add(FilterKind::Court, q.court.clone());
        add(FilterKind::Judge, q.judge.clone());
        if self.page > 1 {
            v.push(("page".to_string(), self.page.to_string()));
        }
        v
    }

    /// Ключ поиска без номера страницы: одинаковые поиски не идут одновременно.
    pub fn search_key(&self) -> String {
        let mut q = self.clone();
        q.page = 1;
        q.cache_key()
    }

    /// Ключ страницы для кэша в памяти: хэш раздела и параметров.
    pub fn cache_key(&self) -> String {
        let mut h = Sha256::new();
        h.update(self.section.as_str().as_bytes());
        for (k, v) in self.query_pairs() {
            h.update([0u8]);
            h.update(k.as_bytes());
            h.update([1u8]);
            h.update(v.as_bytes());
        }
        hex::encode(&h.finalize()[..16])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_skip_unsupported_and_format_dates() {
        let q = SiteQuery {
            text: Some("снижение неустойки".into()),
            area: Some("1011".into()),
            instance: Some("20".into()),
            date_from: NaiveDate::from_ymd_opt(2025, 10, 1),
            date_to: NaiveDate::from_ymd_opt(2025, 12, 31),
            ..Default::default()
        };
        let r = SearchRequest::new(Section::Regular, q.clone(), 2);
        let p = r.query_pairs();
        assert!(p.contains(&("regular-txt".into(), "снижение неустойки".into())));
        assert!(p.contains(&("regular-date_from".into(), "01.10.2025".into())));
        assert!(p.contains(&("regular-workflow_stage".into(), "20".into())));
        assert!(p.contains(&("page".into(), "2".into())));
        let v = SearchRequest::new(Section::Vsrf, q.clone(), 1).query_pairs();
        assert!(!v.iter().any(|(k, _)| k.ends_with("area")));
        assert_eq!(
            q.unsupported_in(Section::Vsrf),
            vec![FilterKind::Area, FilterKind::Instance]
        );
    }

    #[test]
    fn keys() {
        let q = SiteQuery {
            text: Some("x".into()),
            ..Default::default()
        };
        let a = SearchRequest::new(Section::Regular, q.clone(), 1);
        let b = SearchRequest::new(Section::Regular, q.clone(), 3);
        assert_ne!(a.cache_key(), b.cache_key());
        assert_eq!(a.search_key(), b.search_key());
        let c = SearchRequest::new(Section::Magistrate, q, 1);
        assert_ne!(a.cache_key(), c.cache_key());
    }
}
