//! Суточный потолок запросов к sudact (architecture.md, 5.7).
//!
//! Считается каждый отправленный HTTP-запрос. Сутки — по UTC; со сменой даты
//! счётчик обнуляется. Если часы ушли назад, счёт продолжается по прежней дате:
//! потолок нельзя обойти переводом часов.

use chrono::NaiveDate;

use crate::domain::UpstreamError;

#[derive(Debug)]
pub(crate) struct DailyBudget {
    cap: u32,
    date: NaiveDate,
    count: u32,
    total: u64,
}

impl DailyBudget {
    pub(crate) fn new(cap: u32, today: NaiveDate) -> Self {
        DailyBudget {
            cap,
            date: today,
            count: 0,
            total: 0,
        }
    }

    fn roll(&mut self, today: NaiveDate) {
        if today > self.date {
            self.date = today;
            self.count = 0;
        }
    }

    fn exceeded(&self) -> UpstreamError {
        UpstreamError::BudgetExceeded(format!("суточный потолок {} запросов", self.cap))
    }

    /// Есть ли ещё запросы на сегодня — без расхода.
    pub(crate) fn check(&mut self, today: NaiveDate) -> Result<(), UpstreamError> {
        self.roll(today);
        if self.count >= self.cap {
            Err(self.exceeded())
        } else {
            Ok(())
        }
    }

    /// Расход одного запроса непосредственно перед отправкой.
    pub(crate) fn consume(&mut self, today: NaiveDate) -> Result<(), UpstreamError> {
        self.check(today)?;
        self.count += 1;
        self.total = self.total.saturating_add(1);
        Ok(())
    }

    /// Дата и число запросов за неё — для сохранения между перезапусками.
    pub(crate) fn snapshot(&mut self, today: NaiveDate) -> (NaiveDate, u32) {
        self.roll(today);
        (self.date, self.count)
    }

    /// Восстановление счётчика после перезапуска. Учитывается только счёт за
    /// текущие сутки; уже сделанные с момента запуска запросы не теряются.
    pub(crate) fn restore(&mut self, today: NaiveDate, date: NaiveDate, count: u32) {
        self.roll(today);
        if date == self.date {
            self.count = self.count.max(count);
        }
    }

    pub(crate) fn cap(&self) -> u32 {
        self.cap
    }

    /// Всего отправлено с момента запуска.
    pub(crate) fn total(&self) -> u64 {
        self.total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, d).unwrap()
    }

    #[test]
    fn cap_is_enforced_and_resets_next_day() {
        let mut b = DailyBudget::new(2, day(1));
        b.consume(day(1)).unwrap();
        b.consume(day(1)).unwrap();
        let e = b.consume(day(1)).unwrap_err();
        assert_eq!(
            e,
            UpstreamError::BudgetExceeded("суточный потолок 2 запросов".into())
        );
        assert!(b.check(day(1)).is_err());
        assert_eq!(b.snapshot(day(1)), (day(1), 2));
        // Новые сутки по UTC.
        b.consume(day(2)).unwrap();
        assert_eq!(b.snapshot(day(2)), (day(2), 1));
        assert_eq!(b.total(), 3);
        assert_eq!(b.cap(), 2);
    }

    #[test]
    fn clock_going_back_keeps_counting() {
        let mut b = DailyBudget::new(10, day(2));
        b.consume(day(2)).unwrap();
        b.consume(day(1)).unwrap();
        assert_eq!(b.snapshot(day(1)), (day(2), 2));
    }

    #[test]
    fn restore_only_for_today() {
        let mut b = DailyBudget::new(100, day(3));
        b.consume(day(3)).unwrap();
        b.restore(day(3), day(2), 50);
        assert_eq!(b.snapshot(day(3)), (day(3), 1));
        b.restore(day(3), day(3), 40);
        assert_eq!(b.snapshot(day(3)), (day(3), 40));
        // Меньшее значение не отменяет уже сделанные запросы.
        b.restore(day(3), day(3), 5);
        assert_eq!(b.snapshot(day(3)), (day(3), 40));
        b.restore(day(3), day(3), 100);
        assert!(b.check(day(3)).is_err());
    }

    #[test]
    fn zero_cap_forbids_everything() {
        let mut b = DailyBudget::new(0, day(1));
        assert!(b.consume(day(1)).is_err());
        assert_eq!(b.total(), 0);
    }
}
