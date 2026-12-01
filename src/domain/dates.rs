//! Даты: ввод пользователя, формат сайта, русские даты в тексте.

use std::sync::LazyLock;

use chrono::{Datelike, NaiveDate};
use regex::Regex;

/// Разбирает дату пользователя: `ГГГГ-ММ-ДД` или `ДД.ММ.ГГГГ`.
pub fn parse_user_date(s: &str) -> Option<NaiveDate> {
    let s = s.trim();
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .or_else(|_| NaiveDate::parse_from_str(s, "%d.%m.%Y"))
        .ok()
}

/// Формат даты в параметрах формы sudact: `ДД.ММ.ГГГГ`.
pub fn site_date(d: NaiveDate) -> String {
    d.format("%d.%m.%Y").to_string()
}

/// ISO-формат для ответов: `ГГГГ-ММ-ДД`.
pub fn iso_date(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// Номер месяца по русскому названию (родительный или именительный падеж, любой регистр).
pub fn month_from_ru(word: &str) -> Option<u32> {
    let w = word.trim().to_lowercase();
    let w = w.trim_end_matches('.');
    const MONTHS: [(&str, u32); 12] = [
        ("янв", 1),
        ("фев", 2),
        ("мар", 3),
        ("апр", 4),
        ("ма", 5),
        ("июн", 6),
        ("июл", 7),
        ("авг", 8),
        ("сен", 9),
        ("окт", 10),
        ("ноя", 11),
        ("дек", 12),
    ];
    // «май»/«мая»: проверяем явно, чтобы «ма» не поймало «марта».
    if w == "май" || w == "мая" {
        return Some(5);
    }
    MONTHS
        .iter()
        .filter(|(p, _)| *p != "ма")
        .find(|(p, _)| w.starts_with(p))
        .map(|(_, m)| *m)
}

static RU_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)[«\x22]?(\d{1,2})[»\x22]?\s+(января|февраля|марта|апреля|мая|июня|июля|августа|сентября|октября|ноября|декабря)\s+(\d{4})",
    )
    .expect("regex")
});

static NUM_DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d{1,2})\.(\d{1,2})\.(\d{4})\b").expect("regex"));

/// Дата в тексте с позицией и дословной записью.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateMatch {
    pub date: NaiveDate,
    /// Байтовое смещение начала записи в тексте.
    pub start: usize,
    pub end: usize,
}

/// Все даты в тексте: «16 апреля 2026 года», «"16" апреля 2026», «23.09.2026».
/// Возвращаются по порядку появления.
pub fn find_dates(text: &str) -> Vec<DateMatch> {
    let mut out: Vec<DateMatch> = Vec::new();
    for c in RU_DATE.captures_iter(text) {
        let m = c.get(0).expect("group 0");
        let day: u32 = c[1].parse().unwrap_or(0);
        let month = month_from_ru(&c[2]).unwrap_or(0);
        let year: i32 = c[3].parse().unwrap_or(0);
        if let Some(date) = NaiveDate::from_ymd_opt(year, month, day) {
            out.push(DateMatch {
                date,
                start: m.start(),
                end: m.end(),
            });
        }
    }
    for c in NUM_DATE.captures_iter(text) {
        let m = c.get(0).expect("group 0");
        let day: u32 = c[1].parse().unwrap_or(0);
        let month: u32 = c[2].parse().unwrap_or(0);
        let year: i32 = c[3].parse().unwrap_or(0);
        if let Some(date) = NaiveDate::from_ymd_opt(year, month, day) {
            out.push(DateMatch {
                date,
                start: m.start(),
                end: m.end(),
            });
        }
    }
    out.sort_by_key(|d| d.start);
    out
}

/// Первая дата в тексте (для заголовков карточек: «… от 28 декабря 2025 г. …»).
pub fn first_date(text: &str) -> Option<NaiveDate> {
    find_dates(text).into_iter().next().map(|d| d.date)
}

/// Окно дат (включительно).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct DateWindow {
    pub from: NaiveDate,
    pub to: NaiveDate,
}

impl DateWindow {
    pub fn new(from: NaiveDate, to: NaiveDate) -> Option<Self> {
        (from <= to).then_some(DateWindow { from, to })
    }
    pub fn contains(&self, d: NaiveDate) -> bool {
        self.from <= d && d <= self.to
    }
    /// На сколько дней дата выходит за окно (0 — внутри).
    pub fn days_outside(&self, d: NaiveDate) -> i64 {
        if d < self.from {
            (self.from - d).num_days()
        } else if d > self.to {
            (d - self.to).num_days()
        } else {
            0
        }
    }
    pub fn year(y: i32) -> Option<Self> {
        DateWindow::new(
            NaiveDate::from_ymd_opt(y, 1, 1)?,
            NaiveDate::from_ymd_opt(y, 12, 31)?,
        )
    }
    /// Делит окно на две половины (для дробления: год → полугодие → квартал → месяц).
    pub fn halves(&self) -> Option<(DateWindow, DateWindow)> {
        let days = (self.to - self.from).num_days();
        if days < 1 {
            return None;
        }
        let mid = self.from + chrono::Duration::days(days / 2);
        Some((
            DateWindow::new(self.from, mid)?,
            DateWindow::new(mid.succ_opt()?, self.to)?,
        ))
    }
    /// Человекочитаемая метка: `2025`, `2025-01-01..2025-06-30`.
    pub fn label(&self) -> String {
        if self.from.month() == 1
            && self.from.day() == 1
            && self.to.month() == 12
            && self.to.day() == 31
            && self.from.year() == self.to.year()
        {
            format!("{}", self.from.year())
        } else {
            format!("{}..{}", iso_date(self.from), iso_date(self.to))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_dates() {
        assert_eq!(
            parse_user_date("2025-10-01"),
            NaiveDate::from_ymd_opt(2025, 10, 1)
        );
        assert_eq!(
            parse_user_date("01.10.2025"),
            NaiveDate::from_ymd_opt(2025, 10, 1)
        );
        assert!(parse_user_date("1 октября").is_none());
        assert_eq!(
            site_date(NaiveDate::from_ymd_opt(2025, 1, 2).unwrap()),
            "02.01.2025"
        );
    }

    #[test]
    fn months() {
        assert_eq!(month_from_ru("марта"), Some(3));
        assert_eq!(month_from_ru("мая"), Some(5));
        assert_eq!(month_from_ru("Декабря"), Some(12));
        assert_eq!(month_from_ru("foo"), None);
    }

    #[test]
    fn finds_dates_in_text() {
        let t = "Дело № (2-10624/2025) 16 апреля 2026 года ... изготовлено 23.09.2026";
        let d = find_dates(t);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].date, NaiveDate::from_ymd_opt(2026, 4, 16).unwrap());
        assert_eq!(d[1].date, NaiveDate::from_ymd_opt(2026, 9, 23).unwrap());
        assert_eq!(&t[d[0].start..d[0].end], "16 апреля 2026");
        assert_eq!(
            first_date("Решение № 2-1/2025 от 28 декабря 2025 г. по делу"),
            NaiveDate::from_ymd_opt(2025, 12, 28)
        );
        assert_eq!(
            first_date("«05» мая 2024 г."),
            NaiveDate::from_ymd_opt(2024, 5, 5)
        );
    }

    #[test]
    fn windows() {
        let w = DateWindow::year(2025).unwrap();
        assert_eq!(w.label(), "2025");
        let (a, b) = w.halves().unwrap();
        assert_eq!(a.from, NaiveDate::from_ymd_opt(2025, 1, 1).unwrap());
        assert_eq!(b.to, NaiveDate::from_ymd_opt(2025, 12, 31).unwrap());
        assert_eq!(a.to.succ_opt().unwrap(), b.from);
        assert_eq!(
            w.days_outside(NaiveDate::from_ymd_opt(2026, 1, 5).unwrap()),
            5
        );
    }
}
