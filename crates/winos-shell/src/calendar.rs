//! Monthly calendar computation for the GNOME-style WiLi OS Calendar & Notifications popover.

use chrono::{Datelike, Local, NaiveDate};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalendarCell {
    pub day: u32,
    pub in_current_month: bool,
    pub is_today: bool,
}

#[derive(Debug, Clone)]
pub struct MonthCalendar {
    pub title: String,
    pub weeks: Vec<[CalendarCell; 7]>,
}

pub fn build_month_calendar(year: i32, month: u32) -> MonthCalendar {
    let today = Local::now().date_naive();
    let first = NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(today);
    let leading = first.weekday().num_days_from_monday(); // 0 = Mon .. 6 = Sun
    let days_cur = days_in_month(year, month);

    let (prev_y, prev_m) = prev_month(year, month);
    let days_prev = days_in_month(prev_y, prev_m);

    let mut cells = Vec::with_capacity(42);
    for i in 0..leading {
        let day = days_prev - leading + 1 + i;
        cells.push(CalendarCell {
            day,
            in_current_month: false,
            is_today: false,
        });
    }
    for day in 1..=days_cur {
        let is_today = year == today.year() && month == today.month() && day == today.day();
        cells.push(CalendarCell {
            day,
            in_current_month: true,
            is_today,
        });
    }
    let mut next_day = 1u32;
    while cells.len() < 42 {
        cells.push(CalendarCell {
            day: next_day,
            in_current_month: false,
            is_today: false,
        });
        next_day += 1;
    }

    let weeks: Vec<[CalendarCell; 7]> = cells
        .chunks_exact(7)
        .map(|ch| [ch[0], ch[1], ch[2], ch[3], ch[4], ch[5], ch[6]])
        .collect();

    MonthCalendar {
        title: format!("{} {}", month_name_ru(month), year),
        weeks,
    }
}

pub fn prev_month(year: i32, month: u32) -> (i32, u32) {
    if month <= 1 {
        (year - 1, 12)
    } else {
        (year, month - 1)
    }
}

pub fn next_month(year: i32, month: u32) -> (i32, u32) {
    if month >= 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    }
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = next_month(year, month);
    let first = NaiveDate::from_ymd_opt(year, month, 1).unwrap();
    let next = NaiveDate::from_ymd_opt(ny, nm, 1).unwrap();
    (next - first).num_days() as u32
}

fn month_name_ru(month: u32) -> &'static str {
    match month {
        1 => "Январь",
        2 => "Февраль",
        3 => "Март",
        4 => "Апрель",
        5 => "Май",
        6 => "Июнь",
        7 => "Июль",
        8 => "Август",
        9 => "Сентябрь",
        10 => "Октябрь",
        11 => "Ноябрь",
        _ => "Декабрь",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_december_2026_grid_correctly() {
        let cal = build_month_calendar(2026, 12);
        assert_eq!(cal.title, "Декабрь 2026");
        assert_eq!(cal.weeks.len(), 6);
        assert_eq!(days_in_month(2026, 12), 31);
        // Dec 1, 2026 is Tuesday (index 1 in Monday-first week)
        assert!(!cal.weeks[0][0].in_current_month);
        assert_eq!(cal.weeks[0][0].day, 30);
        assert!(cal.weeks[0][1].in_current_month);
        assert_eq!(cal.weeks[0][1].day, 1);
    }
}
