//! Dates as typed after `due:`, `wait:` or `scheduled:`, in the user's time
//! zone.
//!
//! A subset of Taskwarrior's syntax:
//! - `now`, `today` / `sod`, `yesterday`, `tomorrow`, `eod`;
//! - `sow`/`eow`, `som`/`eom`, `soy`/`eoy`: start and end of the current
//!   week (Monday to Sunday), month and year;
//! - weekdays, full or short (`fri`, `friday`): the next one, never today;
//! - `2026-12-04`, `2026-12-04T15:30`, `2026-12-04T15:30:00`;
//! - durations from now: `3d`, `+2w`, `-1h`, `90min`, `2mo`, `1y`.
//!
//! A day without a time means its start (00:00), as in Taskwarrior; `eo*`
//! means the last second of the period.

use taskchampion::chrono::{
    DateTime, Datelike, Days, Duration, Months, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc,
    Weekday,
};

/// Parses `s` relative to `now`, whose time zone is the user's. `None` if
/// it isn't a date this module knows.
pub fn parse_date<Tz: TimeZone>(s: &str, now: &DateTime<Tz>) -> Option<DateTime<Utc>> {
    let s = s.trim().to_ascii_lowercase();
    let today = now.date_naive();
    let tz = now.timezone();
    let start = |d: NaiveDate| local(&tz, d.and_time(NaiveTime::MIN));
    let end = |d: NaiveDate| start(d.succ_opt()?).map(|t| t - Duration::seconds(1));

    match s.as_str() {
        "now" => return Some(now.to_utc()),
        "today" | "sod" => return start(today),
        "yesterday" => return start(today.pred_opt()?),
        "tomorrow" => return start(today.succ_opt()?),
        "eod" => return end(today),
        "sow" => return start(week_start(today)),
        "eow" => return end(week_start(today) + Days::new(6)),
        "som" => return start(today.with_day(1)?),
        "eom" => return end((today.with_day(1)? + Months::new(1)).pred_opt()?),
        "soy" => return start(NaiveDate::from_ymd_opt(today.year(), 1, 1)?),
        "eoy" => return end(NaiveDate::from_ymd_opt(today.year(), 12, 31)?),
        _ => {}
    }
    if let Some(day) = weekday(&s) {
        let ahead = (7 + day.num_days_from_monday() - today.weekday().num_days_from_monday()) % 7;
        let ahead = if ahead == 0 { 7 } else { ahead };
        return start(today + Days::new(ahead.into()));
    }
    if let Ok(d) = NaiveDate::parse_from_str(&s, "%Y-%m-%d") {
        return start(d);
    }
    for format in ["%Y-%m-%dt%H:%M", "%Y-%m-%dt%H:%M:%S"] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(&s, format) {
            return local(&tz, dt);
        }
    }
    duration_from(&s, now)
}

/// A short label for a date, relative to `now` in its time zone: `today`,
/// `tomorrow`, `yesterday`, `3d`, `-2d`, `2w`, `-5mo`.
pub fn relative_label<Tz: TimeZone>(date: DateTime<Utc>, now: &DateTime<Tz>) -> String {
    let day = date.with_timezone(&now.timezone()).date_naive();
    let days = (day - now.date_naive()).num_days();
    match days {
        0 => "today".to_owned(),
        1 => "tomorrow".to_owned(),
        -1 => "yesterday".to_owned(),
        d if d.abs() < 14 => format!("{d}d"),
        d if d.abs() < 60 => format!("{}w", d / 7),
        d if d.abs() < 730 => format!("{}mo", d / 30),
        d => format!("{}y", d / 365),
    }
}

/// A local time to UTC. In a DST gap, the first valid time after it.
fn local<Tz: TimeZone>(tz: &Tz, naive: NaiveDateTime) -> Option<DateTime<Utc>> {
    tz.from_local_datetime(&naive)
        .earliest()
        .or_else(|| {
            tz.from_local_datetime(&(naive + Duration::hours(1)))
                .earliest()
        })
        .map(|t| t.to_utc())
}

fn week_start(day: NaiveDate) -> NaiveDate {
    day - Days::new(day.weekday().num_days_from_monday().into())
}

fn weekday(s: &str) -> Option<Weekday> {
    Some(match s {
        "mon" | "monday" => Weekday::Mon,
        "tue" | "tues" | "tuesday" => Weekday::Tue,
        "wed" | "wednesday" => Weekday::Wed,
        "thu" | "thur" | "thurs" | "thursday" => Weekday::Thu,
        "fri" | "friday" => Weekday::Fri,
        "sat" | "saturday" => Weekday::Sat,
        "sun" | "sunday" => Weekday::Sun,
        _ => return None,
    })
}

/// `3d`, `+2w`, `-1h`: `now` moved by that much.
fn duration_from<Tz: TimeZone>(s: &str, now: &DateTime<Tz>) -> Option<DateTime<Utc>> {
    let (negative, rest) = match s.as_bytes().first()? {
        b'+' => (false, &s[1..]),
        b'-' => (true, &s[1..]),
        _ => (false, s),
    };
    let split = rest.find(|c: char| !c.is_ascii_digit())?;
    let (number, unit) = rest.split_at(split);
    let n: u32 = number.parse().ok()?;
    let now = now.to_utc();
    let fixed = |d: Duration| {
        if negative {
            now.checked_sub_signed(d)
        } else {
            now.checked_add_signed(d)
        }
    };
    let months = |m: u32| {
        if negative {
            now.checked_sub_months(Months::new(m))
        } else {
            now.checked_add_months(Months::new(m))
        }
    };
    let n64 = i64::from(n);
    match unit {
        "min" | "mins" | "minute" | "minutes" => fixed(Duration::minutes(n64)),
        "h" | "hr" | "hrs" | "hour" | "hours" => fixed(Duration::hours(n64)),
        "d" | "day" | "days" => fixed(Duration::days(n64)),
        "w" | "wk" | "wks" | "week" | "weeks" => fixed(Duration::weeks(n64)),
        "mo" | "mos" | "month" | "months" => months(n),
        "y" | "yr" | "yrs" | "year" | "years" => months(n.checked_mul(12)?),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use taskchampion::chrono::FixedOffset;

    /// Tuesday 1 December 2026, 15:30 in UTC+1.
    fn now() -> DateTime<FixedOffset> {
        FixedOffset::east_opt(3600)
            .unwrap()
            .with_ymd_and_hms(2026, 12, 1, 15, 30, 0)
            .unwrap()
    }

    /// The local (UTC+1) time of a parsed date, for readable asserts.
    fn at(s: &str) -> String {
        parse_date(s, &now())
            .unwrap_or_else(|| panic!("{s} should parse"))
            .with_timezone(&now().timezone())
            .format("%Y-%m-%d %H:%M:%S")
            .to_string()
    }

    #[test]
    fn named_days() {
        assert_eq!(at("now"), "2026-12-01 15:30:00");
        assert_eq!(at("today"), "2026-12-01 00:00:00");
        assert_eq!(at("Tomorrow"), "2026-12-02 00:00:00");
        assert_eq!(at("yesterday"), "2026-11-30 00:00:00");
        assert_eq!(at("eod"), "2026-12-01 23:59:59");
    }

    #[test]
    fn periods() {
        assert_eq!(at("sow"), "2026-11-30 00:00:00");
        assert_eq!(at("eow"), "2026-12-06 23:59:59");
        assert_eq!(at("som"), "2026-12-01 00:00:00");
        assert_eq!(at("eom"), "2026-12-31 23:59:59");
        assert_eq!(at("soy"), "2026-01-01 00:00:00");
        assert_eq!(at("eoy"), "2026-12-31 23:59:59");
    }

    #[test]
    fn weekdays_are_always_ahead() {
        assert_eq!(at("fri"), "2026-12-04 00:00:00");
        assert_eq!(at("monday"), "2026-12-07 00:00:00");
        // Today is a Tuesday: the next one.
        assert_eq!(at("tue"), "2026-12-08 00:00:00");
    }

    #[test]
    fn iso() {
        assert_eq!(at("2027-01-15"), "2027-01-15 00:00:00");
        assert_eq!(at("2027-01-15T09:45"), "2027-01-15 09:45:00");
        assert_eq!(at("2027-01-15T09:45:30"), "2027-01-15 09:45:30");
    }

    #[test]
    fn durations() {
        assert_eq!(at("3d"), "2026-12-04 15:30:00");
        assert_eq!(at("+2w"), "2026-12-15 15:30:00");
        assert_eq!(at("-1h"), "2026-12-01 14:30:00");
        assert_eq!(at("90min"), "2026-12-01 17:00:00");
        assert_eq!(at("2mo"), "2027-02-01 15:30:00");
        assert_eq!(at("1y"), "2027-12-01 15:30:00");
    }

    #[test]
    fn rejects() {
        for s in ["", "soon", "3", "d", "3x", "2026-13-01", "+"] {
            assert_eq!(parse_date(s, &now()), None, "{s:?}");
        }
    }

    #[test]
    fn labels() {
        let label = |s: &str| relative_label(parse_date(s, &now()).unwrap(), &now());
        assert_eq!(label("eod"), "today");
        assert_eq!(label("tomorrow"), "tomorrow");
        assert_eq!(label("yesterday"), "yesterday");
        assert_eq!(label("fri"), "3d");
        assert_eq!(label("-5d"), "-5d");
        assert_eq!(label("3w"), "3w");
        assert_eq!(label("5mo"), "5mo");
    }
}
