//! Schedule engine: `ScheduleSpec`, next-occurrence computation, the
//! `cron5-v1` dialect, DST semantics and misfire/dedup helpers
//! (doc/01 搂6.2.1, doc/02 搂10).
//!
//! Pure domain code: only `chrono`, `chrono-tz` and `serde`.

use chrono::{
    DateTime, Datelike, Duration, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, SecondsFormat,
    TimeZone, Timelike, Utc, Weekday,
};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

/// Scheduler tolerance in seconds (doc/01 搂6.2.1: 璋冨害寤惰繜瀹瑰樊涓?60 绉?.
pub const MISFIRE_TOLERANCE_SECS: i64 = 60;

/// A trigger plan (doc/01 搂6.2.1). Serialized with a `"type"` tag and
/// camelCase fields, e.g. `{"type":"daily","localTime":"09:00:00",
/// "timeZone":"Asia/Shanghai"}`.
///
/// - `daily`/`weekly` store a local wall-clock time plus an IANA zone.
/// - `interval` stores a UTC anchor and a period of at least 60 seconds.
/// - `cron` stores a `cron5-v1` expression (minute hour day-of-month month
///   day-of-week 鈥?no seconds, no years) plus an IANA zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ScheduleSpec {
    Daily {
        local_time: NaiveTime,
        time_zone: String,
    },
    Weekly {
        local_time: NaiveTime,
        #[specta(type = String)]
        weekday: Weekday,
        time_zone: String,
    },
    Interval {
        anchor_at: DateTime<Utc>,
        period_secs: u64,
    },
    Cron {
        expression: String,
        time_zone: String,
    },
}

impl ScheduleSpec {
    /// Field validation (doc/01 搂6.2.1).
    ///
    /// - `interval` periods must be at least 60 seconds.
    /// - Every time zone must parse as an IANA id via [`chrono_tz::Tz`].
    /// - `cron` expressions must satisfy the `cron5-v1` dialect: exactly
    ///   five fields (no seconds, no year), in-range values, known
    ///   month/day names.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            ScheduleSpec::Daily { time_zone, .. }
            | ScheduleSpec::Weekly { time_zone, .. }
            | ScheduleSpec::Cron { time_zone, .. } => {
                parse_tz(time_zone)?;
            }
            ScheduleSpec::Interval { period_secs, .. } => {
                if *period_secs < 60 {
                    return Err(format!(
                        "interval period_secs must be >= 60, got {period_secs}"
                    ));
                }
            }
        }
        if let ScheduleSpec::Cron { expression, .. } = self {
            let expr = parse_cron(expression)?;
            // Satisfiability: a day-of-month that can never occur in any
            // allowed month would pass syntax checks but never fire (and
            // panic in next_after() after the bounded scan). Vixie OR: when
            // BOTH dom and dow are restricted, the dow side alone keeps the
            // expression satisfiable (every allowed weekday recurs in every
            // month), so the check only guards the dom-only case.
            if expr.dom_restricted && !expr.dow_restricted {
                check_dom_satisfiable(&expr)?;
            }
        }
        Ok(())
    }

    /// Next occurrence strictly after `after` (UTC). Infallible by contract:
    /// an invalid spec (bad zone, bad cron, period 0) panics 鈥?call
    /// [`ScheduleSpec::validate`] first.
    ///
    /// - Daily/Weekly: next local wall-clock occurrence in the spec's zone;
    ///   nonexistent local times (DST spring gap) are skipped, repeated ones
    ///   (fall back) resolve to the earliest mapping only.
    /// - Interval: smallest `anchor + k * period > after` with UTC math
    ///   (no DST awareness).
    /// - Cron: next `cron5-v1` match in the spec's zone.
    pub fn next_after(&self, after: DateTime<Utc>) -> DateTime<Utc> {
        match self {
            ScheduleSpec::Daily {
                local_time,
                time_zone,
            } => next_daily(*local_time, &must_tz(time_zone), after),
            ScheduleSpec::Weekly {
                local_time,
                weekday,
                time_zone,
            } => next_weekly(*local_time, *weekday, &must_tz(time_zone), after),
            ScheduleSpec::Interval {
                anchor_at,
                period_secs,
            } => next_interval(*anchor_at, *period_secs, after),
            ScheduleSpec::Cron {
                expression,
                time_zone,
            } => {
                let expr = parse_cron(expression)
                    .unwrap_or_else(|e| panic!("invalid cron expression {expression:?}: {e}"));
                next_cron(&expr, &must_tz(time_zone), after)
            }
        }
    }
}

/// A fired occurrence is a misfire when the clock is more than
/// [`MISFIRE_TOLERANCE_SECS`] past it (doc/01 搂6.2.1, doc/02 搂10.2).
/// Exactly `scheduled_at + 60s` is still on time.
pub fn is_misfire(scheduled_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    now > scheduled_at + Duration::seconds(MISFIRE_TOLERANCE_SECS)
}

/// Dedup key for one planned occurrence: `(registrationId, scheduledAt)`
/// (doc/01 搂6.2.1, doc/03 搂28.2) 鈥?the registration UUID plus the
/// occurrence as RFC3339 with seconds precision, UTC, `Z` suffix 鈥?/// e.g. `"reg-1:2026-11-12T04:00:00Z"`. The key depends only on that pair,
/// never on whether an Execution was created for the occurrence.
#[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
pub fn schedule_dedup_key(registration_id: &str, scheduled_at: DateTime<Utc>) -> String {
    format!(
        "{registration_id}:{}",
        scheduled_at.to_rfc3339_opts(SecondsFormat::Secs, true)
    )
}

// ---------------------------------------------------------------------------
// Time zone handling / DST semantics
// ---------------------------------------------------------------------------

fn parse_tz(tz: &str) -> Result<Tz, String> {
    tz.parse::<Tz>()
        .map_err(|_| format!("unknown IANA time zone {tz:?}"))
}

fn must_tz(tz: &str) -> Tz {
    parse_tz(tz).unwrap_or_else(|e| panic!("{e}"))
}

/// Resolve a local wall-clock datetime in `tz` to a UTC instant.
///
/// - `None` 鈥?the local time does not exist (DST spring gap): the caller
///   skips this candidate.
/// - `Ambiguous` 鈥?the local time occurs twice (DST fall back): only the
///   earliest mapping fires (doc/01 搂6.2.1 "閲嶅鐨勬湰鍦版椂鍒诲彧鎵ц绗竴娆?).
fn resolve_local(tz: &Tz, local: NaiveDateTime) -> Option<DateTime<Utc>> {
    match tz.from_local_datetime(&local) {
        LocalResult::None => None,
        LocalResult::Single(dt) => Some(dt.with_timezone(&Utc)),
        LocalResult::Ambiguous(a, b) => {
            let earliest = if a <= b { a } else { b };
            Some(earliest.with_timezone(&Utc))
        }
    }
}

// ---------------------------------------------------------------------------
// Next-occurrence computation
// ---------------------------------------------------------------------------

fn next_daily(local_time: NaiveTime, tz: &Tz, after: DateTime<Utc>) -> DateTime<Utc> {
    let mut date = after.with_timezone(tz).date_naive();
    // A DST gap skips at most one day; otherwise the second candidate is
    // always past `after` 鈥?the cap is a safety net only.
    for _ in 0..16 {
        if let Some(dt) = resolve_local(tz, date.and_time(local_time)) {
            if dt > after {
                return dt;
            }
        }
        date = date
            .succ_opt()
            .expect("date range exhausted while computing daily schedule");
    }
    panic!("no daily occurrence found after {after:?}");
}

fn next_weekly(
    local_time: NaiveTime,
    weekday: Weekday,
    tz: &Tz,
    after: DateTime<Utc>,
) -> DateTime<Utc> {
    let base = after.with_timezone(tz).date_naive();
    let mut offset = (i64::from(weekday.num_days_from_monday())
        - i64::from(base.weekday().num_days_from_monday()))
    .rem_euclid(7);
    for _ in 0..16 {
        let date = base + Duration::days(offset);
        if let Some(dt) = resolve_local(tz, date.and_time(local_time)) {
            if dt > after {
                return dt;
            }
        }
        offset += 7;
    }
    panic!("no weekly occurrence found after {after:?}");
}

fn next_interval(anchor_at: DateTime<Utc>, period_secs: u64, after: DateTime<Utc>) -> DateTime<Utc> {
    if period_secs == 0 {
        panic!("interval period_secs must be >= 60 (call validate() first)");
    }
    if anchor_at > after {
        return anchor_at;
    }
    // Smallest k >= 0 with anchor + k * period > after; anchor <= after here,
    // so k >= 1 and elapsed >= 0.
    let elapsed = (after - anchor_at).num_seconds();
    let k = i128::from(elapsed) / i128::from(period_secs) + 1;
    let delta = i64::try_from(k * i128::from(period_secs)).expect("interval period overflow");
    anchor_at + Duration::seconds(delta)
}

/// Scan the allowed (hour, minute) pairs of one local day, starting at
/// `from`, and return the first that resolves to a UTC instant `> after`.
/// DST-gap candidates are skipped; ambiguous ones use the earliest mapping
/// and are dropped if that mapping already lies at or before `after`.
fn scan_day(
    expr: &CronExpr,
    tz: &Tz,
    date: NaiveDate,
    from: NaiveTime,
    after: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    for &hour in &expr.hours {
        if hour < from.hour() {
            continue;
        }
        for &minute in &expr.minutes {
            if hour == from.hour() && minute < from.minute() {
                continue;
            }
            let local = date
                .and_time(NaiveTime::from_hms_opt(hour, minute, 0).expect("valid hour/minute"));
            if let Some(dt) = resolve_local(tz, local) {
                if dt > after {
                    return Some(dt);
                }
            }
        }
    }
    None
}

/// How far the cron day scan may run before giving up. 8 脳 366 days always
/// covers the next leap day; expressions such as `0 0 30 2 *` (Feb 30) never
/// match and panic at this bound instead of looping forever.
const CRON_SCAN_DAYS: i64 = 366 * 8;

fn next_cron(expr: &CronExpr, tz: &Tz, after: DateTime<Utc>) -> DateTime<Utc> {
    let local_after = after.with_timezone(tz);
    // Occurrences sit on minute boundaries: start at the first full minute
    // strictly after `after` (also correct when `after` has seconds).
    let start_of_minute = NaiveTime::from_hms_opt(local_after.hour(), local_after.minute(), 0)
        .expect("valid minute");
    let mut cursor = local_after.date_naive().and_time(start_of_minute) + Duration::minutes(1);
    let scan_limit = cursor
        .date()
        .checked_add_signed(Duration::days(CRON_SCAN_DAYS))
        .expect("cron scan window exceeds the representable date range");
    loop {
        let date = cursor.date();
        if date > scan_limit {
            panic!("cron expression has no matching occurrence within {CRON_SCAN_DAYS} days after {after:?}");
        }
        // 1. Month filter 鈥?jump whole months at once.
        if !expr.months.contains(&date.month()) {
            cursor = first_day_next_month(date).and_time(NaiveTime::MIN);
            continue;
        }
        // 2. Day filter (Vixie OR) 鈥?advance day-level when no time can match.
        if !expr.day_matches(date) {
            cursor = date
                .succ_opt()
                .expect("date range exhausted while computing cron schedule")
                .and_time(NaiveTime::MIN);
            continue;
        }
        // 3. Allowed (hour, minute) vectors for this day.
        if let Some(dt) = scan_day(expr, tz, date, cursor.time(), after) {
            return dt;
        }
        cursor = date
            .succ_opt()
            .expect("date range exhausted while computing cron schedule")
            .and_time(NaiveTime::MIN);
    }
}

fn first_day_next_month(date: NaiveDate) -> NaiveDate {
    let (year, month) = if date.month() == 12 {
        (date.year() + 1, 1)
    } else {
        (date.year(), date.month() + 1)
    };
    NaiveDate::from_ymd_opt(year, month, 1)
        .expect("date range exhausted while advancing months")
}

// ---------------------------------------------------------------------------
// cron5-v1 parser (doc/01 搂6.2.1, doc/02 搂10.1)
// ---------------------------------------------------------------------------

/// Month names `JAN..DEC`, index + 1 = field value.
const MONTH_NAMES: [&str; 12] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];

/// Day names `SUN..SAT`, index = field value (0 = Sunday).
const DAY_NAMES: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];

/// A parsed `cron5-v1` expression: sorted, deduplicated value sets plus the
/// Vixie restriction flags of the day-of-month / day-of-week fields.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CronExpr {
    minutes: Vec<u32>,
    hours: Vec<u32>,
    days_of_month: Vec<u32>,
    months: Vec<u32>,
    /// 0..=6 with 0 = Sunday (field value 7 is normalized to 0).
    days_of_week: Vec<u32>,
    /// Raw field was not exactly `*`.
    dom_restricted: bool,
    dow_restricted: bool,
}

impl CronExpr {
    /// Vixie day matching: if BOTH day-of-month and day-of-week are
    /// restricted, a day matches when EITHER matches; if only one is
    /// restricted, that one alone constrains; if neither, any day matches.
    fn day_matches(&self, date: NaiveDate) -> bool {
        let dom = self.days_of_month.contains(&date.day());
        let dow = self
            .days_of_week
            .contains(&date.weekday().num_days_from_sunday());
        match (self.dom_restricted, self.dow_restricted) {
            (true, true) => dom || dow,
            (true, false) => dom,
            (false, true) => dow,
            (false, false) => true,
        }
    }
}

/// Maximum days a month can have (February counted with a leap day).
const MONTH_MAX_DAYS: [(u32, u32); 12] = [
    (1, 31),
    (2, 29),
    (3, 31),
    (4, 30),
    (5, 31),
    (6, 30),
    (7, 31),
    (8, 31),
    (9, 30),
    (10, 31),
    (11, 30),
    (12, 31),
];

fn max_days_of_month(month: u32) -> u32 {
    MONTH_MAX_DAYS
        .iter()
        .find(|(m, _)| *m == month)
        .map_or(0, |(_, days)| *days)
}

/// Every allowed day-of-month must be able to occur in at least one allowed
/// month 鈥?otherwise the expression can never match (e.g. `0 0 30 2 *`,
/// February never has a 30th). Callers apply this only to the dom-restricted
/// case; under Vixie OR a restricted dow side always saves the expression.
fn check_dom_satisfiable(expr: &CronExpr) -> Result<(), String> {
    for &dom in &expr.days_of_month {
        if !expr.months.iter().any(|&m| max_days_of_month(m) >= dom) {
            return Err(format!(
                "day-of-month {dom} cannot occur in any allowed month \
                 (allowed months {:?} never have day {dom})",
                expr.months
            ));
        }
    }
    Ok(())
}

fn parse_cron(expression: &str) -> Result<CronExpr, String> {
    let fields: Vec<&str> = expression.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!(
            "cron5-v1 requires exactly 5 fields (minute hour day-of-month month day-of-week), \
             got {} in {expression:?}",
            fields.len()
        ));
    }
    let minutes = parse_field(fields[0], "minute", 0, 59, None, 0)?;
    let hours = parse_field(fields[1], "hour", 0, 23, None, 0)?;
    let days_of_month = parse_field(fields[2], "day-of-month", 1, 31, None, 0)?;
    let months = parse_field(fields[3], "month", 1, 12, Some(&MONTH_NAMES), 1)?;
    let mut days_of_week = parse_field(fields[4], "day-of-week", 0, 7, Some(&DAY_NAMES), 0)?;
    // 7 is an alternate spelling of Sunday 鈫?normalize to 0.
    for day in &mut days_of_week {
        if *day == 7 {
            *day = 0;
        }
    }
    days_of_week.sort_unstable();
    days_of_week.dedup();

    Ok(CronExpr {
        minutes,
        hours,
        days_of_month,
        months,
        days_of_week,
        dom_restricted: fields[2] != "*",
        dow_restricted: fields[4] != "*",
    })
}

/// Parse one cron field: comma-separated terms of `*`, `a-b`, a single
/// value, optionally `/n` steps (`*/n`, `a-b/n`, `a/n` spans `a..=max`).
/// Names are accepted case-insensitively for month and day-of-week fields.
fn parse_field(
    field: &str,
    label: &str,
    min: u32,
    max: u32,
    names: Option<&'static [&'static str]>,
    name_base: u32,
) -> Result<Vec<u32>, String> {
    let mut values = Vec::new();
    for term in field.split(',') {
        if term.is_empty() {
            return Err(format!("{label}: empty list element in {field:?}"));
        }
        let (range_part, step) = match term.split_once('/') {
            Some((range_part, step_str)) => {
                let step: u32 = step_str
                    .parse()
                    .map_err(|_| format!("{label}: invalid step {step_str:?} in {term:?}"))?;
                if step == 0 {
                    return Err(format!("{label}: step must be >= 1 in {term:?}"));
                }
                (range_part, Some(step))
            }
            None => (term, None),
        };
        if range_part.is_empty() {
            return Err(format!("{label}: missing value before step in {term:?}"));
        }
        let (lo, hi) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let lo = parse_value(a, label, min, max, names, name_base)?;
            let hi = parse_value(b, label, min, max, names, name_base)?;
            if lo > hi {
                return Err(format!("{label}: descending range {a}-{b}"));
            }
            (lo, hi)
        } else {
            let v = parse_value(range_part, label, min, max, names, name_base)?;
            // `a/n` steps from `a` to the field maximum.
            if step.is_some() {
                (v, max)
            } else {
                (v, v)
            }
        };
        let step = step.unwrap_or(1);
        let mut v = lo;
        while v <= hi {
            values.push(v);
            match v.checked_add(step) {
                Some(next) => v = next,
                None => break,
            }
        }
    }
    values.sort_unstable();
    values.dedup();
    Ok(values)
}

/// A single cron value: an unsigned number or a name from the field's table.
fn parse_value(
    token: &str,
    label: &str,
    min: u32,
    max: u32,
    names: Option<&'static [&'static str]>,
    name_base: u32,
) -> Result<u32, String> {
    let value = match token.parse::<u32>() {
        Ok(v) => v,
        Err(_) => {
            let names =
                names.ok_or_else(|| format!("{label}: {token:?} is not a number and has no names"))?;
            let index = names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(token))
                .ok_or_else(|| format!("{label}: unknown name {token:?}"))?;
            name_base + index as u32
        }
    };
    if !(min..=max).contains(&value) {
        return Err(format!(
            "{label} value {value} out of range {min}..={max}"
        ));
    }
    Ok(value)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn time(h: u32, m: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(h, m, 0).unwrap()
    }

    // -- daily ---------------------------------------------------------------

    #[test]
    fn daily_next_before_and_after_occurrence() {
        // 09:00 Asia/Shanghai (UTC+8, no DST) 鈫?01:00Z
        let spec = ScheduleSpec::Daily {
            local_time: time(9, 0),
            time_zone: "Asia/Shanghai".into(),
        };
        assert!(spec.validate().is_ok());
        // before today's occurrence 鈫?same day
        assert_eq!(spec.next_after(utc("2026-05-01T00:00:00Z")), utc("2026-05-01T01:00:00Z"));
        assert_eq!(spec.next_after(utc("2026-05-01T00:59:59Z")), utc("2026-05-01T01:00:00Z"));
        // exactly at the occurrence 鈫?strictly after 鈫?next day
        assert_eq!(spec.next_after(utc("2026-05-01T01:00:00Z")), utc("2026-05-02T01:00:00Z"));
        // after the occurrence 鈫?next day
        assert_eq!(spec.next_after(utc("2026-05-01T01:00:01Z")), utc("2026-05-02T01:00:00Z"));
    }

    #[test]
    fn daily_midnight_rollover() {
        let spec = ScheduleSpec::Daily {
            local_time: time(0, 0),
            time_zone: "Asia/Shanghai".into(),
        };
        // local May 1 20:00 鈫?next local midnight = May 2 00:00 CST = May 1 16:00Z
        assert_eq!(spec.next_after(utc("2026-05-01T12:00:00Z")), utc("2026-05-01T16:00:00Z"));
        // local May 1 23:59:59 鈫?still May 2 00:00 CST
        assert_eq!(spec.next_after(utc("2026-05-01T15:59:59Z")), utc("2026-05-01T16:00:00Z"));
        // exactly midnight local 鈫?strictly after 鈫?following midnight
        assert_eq!(spec.next_after(utc("2026-05-01T16:00:00Z")), utc("2026-05-02T16:00:00Z"));
    }

    // -- weekly --------------------------------------------------------------

    #[test]
    fn weekly_next_and_year_rollover() {
        let spec = ScheduleSpec::Weekly {
            local_time: time(10, 0),
            weekday: Weekday::Mon,
            time_zone: "UTC".into(),
        };
        // Wed 2026-12-30 鈫?next Monday rolls into the next year
        assert_eq!(spec.next_after(utc("2026-12-30T00:00:00Z")), utc("2027-01-04T10:00:00Z"));
        assert_eq!(spec.next_after(utc("2026-12-30T12:00:00Z")), utc("2027-01-04T10:00:00Z"));
        // Monday before its occurrence 鈫?same day
        assert_eq!(spec.next_after(utc("2026-12-28T09:00:00Z")), utc("2026-12-28T10:00:00Z"));
        // Monday exactly at the occurrence 鈫?next year
        assert_eq!(spec.next_after(utc("2026-12-28T10:00:00Z")), utc("2027-01-04T10:00:00Z"));

        // weekly in a non-UTC zone, boundary across the year
        let spec_cst = ScheduleSpec::Weekly {
            local_time: time(8, 0),
            weekday: Weekday::Wed,
            time_zone: "Asia/Shanghai".into(),
        };
        // 2026-12-30 00:00Z = 08:00 CST exactly 鈫?next Wednesday 2027-01-06 08:00 CST
        assert_eq!(spec_cst.next_after(utc("2026-12-30T00:00:00Z")), utc("2027-01-06T00:00:00Z"));
        // one second before 鈫?same-day occurrence
        assert_eq!(spec_cst.next_after(utc("2026-12-29T23:59:59Z")), utc("2026-12-30T00:00:00Z"));
    }

    // -- interval ------------------------------------------------------------

    #[test]
    fn interval_strictly_after_anchor_and_boundaries() {
        let anchor = utc("2026-01-01T00:00:00Z");
        let spec = ScheduleSpec::Interval {
            anchor_at: anchor,
            period_secs: 3600,
        };
        // before the anchor 鈫?the anchor itself (k = 0)
        assert_eq!(spec.next_after(utc("2025-12-31T23:59:59Z")), utc("2026-01-01T00:00:00Z"));
        // exactly at the anchor 鈫?k > 0 鈫?first period after it
        assert_eq!(spec.next_after(utc("2026-01-01T00:00:00Z")), utc("2026-01-01T01:00:00Z"));
        // just before a tick 鈫?that tick
        assert_eq!(spec.next_after(utc("2026-01-01T01:59:59Z")), utc("2026-01-01T02:00:00Z"));
        // exactly on a tick 鈫?the next one (k must be > 0 beyond it)
        assert_eq!(spec.next_after(utc("2026-01-01T02:00:00Z")), utc("2026-01-01T03:00:00Z"));
        // sub-second past a tick 鈫?still the next tick
        assert_eq!(spec.next_after(utc("2026-01-01T02:00:00.500Z")), utc("2026-01-01T03:00:00Z"));

        // minimum period (60s) behaves
        let spec60 = ScheduleSpec::Interval {
            anchor_at: anchor,
            period_secs: 60,
        };
        assert_eq!(spec60.next_after(anchor), utc("2026-01-01T00:01:00Z"));
        assert_eq!(spec60.next_after(utc("2026-01-01T00:01:00Z")), utc("2026-01-01T00:02:00Z"));
    }

    // -- cron parsing --------------------------------------------------------

    #[test]
    fn cron_parse_valid_expressions() {
        let e = parse_cron("*/15 9-17 * * MON-FRI").unwrap();
        assert_eq!(e.minutes, vec![0, 15, 30, 45]);
        assert_eq!(e.hours, (9..=17).collect::<Vec<u32>>());
        assert_eq!(e.months, (1..=12).collect::<Vec<u32>>());
        assert_eq!(e.days_of_month, (1..=31).collect::<Vec<u32>>());
        assert_eq!(e.days_of_week, vec![1, 2, 3, 4, 5]); // Mon..Fri
        assert!(!e.dom_restricted);
        assert!(e.dow_restricted);

        let e = parse_cron("0 0 1 1 *").unwrap();
        assert_eq!(e.minutes, vec![0]);
        assert_eq!(e.hours, vec![0]);
        assert_eq!(e.days_of_month, vec![1]);
        assert_eq!(e.months, vec![1]);
        assert!(e.dom_restricted);
        assert!(!e.dow_restricted);

        let e = parse_cron("0 0 1 JAN,MAR *").unwrap();
        assert_eq!(e.months, vec![1, 3]);
        // case-insensitive names
        assert!(parse_cron("0 0 1 jan,mar *").is_ok());
        assert!(parse_cron("*/15 9-17 * * mon-fri").is_ok());
        // 7 = Sunday normalizes to 0
        let e = parse_cron("0 0 * * 7").unwrap();
        assert_eq!(e.days_of_week, vec![0]);
    }

    #[test]
    fn cron_parse_invalid_expressions() {
        // 6 fields (seconds field not allowed)
        assert!(parse_cron("0 0 0 1 1 *").is_err());
        // out-of-range values
        assert!(parse_cron("61 * * * *").is_err());
        assert!(parse_cron("0 25 * * *").is_err());
        assert!(parse_cron("0 0 32 * *").is_err());
        assert!(parse_cron("0 0 * 13 *").is_err());
        assert!(parse_cron("0 0 * * 8").is_err());
        // unknown name
        assert!(parse_cron("0 0 * * FOO").is_err());
        assert!(parse_cron("0 0 * FOO *").is_err());
        // empty / wrong field count
        assert!(parse_cron("").is_err());
        assert!(parse_cron("0 0 * *").is_err());
        // bad steps and descending ranges
        assert!(parse_cron("*/0 * * * *").is_err());
        assert!(parse_cron("5-1 * * * *").is_err());
        // empty list element
        assert!(parse_cron("1,,2 * * * *").is_err());
    }

    // -- Vixie OR semantics --------------------------------------------------

    #[test]
    fn cron_vixie_or_both_restricted() {
        // dom AND dow restricted 鈫?a day matches if EITHER matches.
        let spec = ScheduleSpec::Cron {
            expression: "0 12 15 * FRI".into(),
            time_zone: "UTC".into(),
        };
        assert!(spec.validate().is_ok());
        // Tue Mar 10 鈫?next Friday Mar 13 (dow) beats the 15th (dom)
        assert_eq!(spec.next_after(utc("2026-03-10T00:00:00Z")), utc("2026-03-13T12:00:00Z"));
        // exactly Friday noon 鈫?the 15th (Sun, dom) comes before Fri Mar 20
        assert_eq!(spec.next_after(utc("2026-03-13T12:00:00Z")), utc("2026-03-15T12:00:00Z"));
        // after the 15th 鈫?next Friday
        assert_eq!(spec.next_after(utc("2026-03-15T12:00:00Z")), utc("2026-03-20T12:00:00Z"));
        // then Friday again (Mar 27) before Apr 13
        assert_eq!(spec.next_after(utc("2026-03-20T12:00:00Z")), utc("2026-03-27T12:00:00Z"));
    }

    #[test]
    fn cron_single_restricted_field_alone_constrains() {
        // only dom restricted 鈫?Fridays must NOT match
        let dom_only = ScheduleSpec::Cron {
            expression: "0 12 15 * *".into(),
            time_zone: "UTC".into(),
        };
        assert_eq!(dom_only.next_after(utc("2026-03-13T12:00:00Z")), utc("2026-03-15T12:00:00Z"));
        assert_eq!(dom_only.next_after(utc("2026-03-15T12:00:00Z")), utc("2026-04-15T12:00:00Z"));

        // only dow restricted 鈫?the 15th must NOT match
        let dow_only = ScheduleSpec::Cron {
            expression: "0 12 * * FRI".into(),
            time_zone: "UTC".into(),
        };
        assert_eq!(dow_only.next_after(utc("2026-03-13T12:00:00Z")), utc("2026-03-20T12:00:00Z"));

        // both unrestricted 鈫?every day
        let any = ScheduleSpec::Cron {
            expression: "0 12 * * *".into(),
            time_zone: "UTC".into(),
        };
        assert_eq!(any.next_after(utc("2026-03-13T12:00:00Z")), utc("2026-03-14T12:00:00Z"));
    }

    // -- cron time advance ---------------------------------------------------

    #[test]
    fn cron_strictly_after_and_time_advance() {
        let spec = ScheduleSpec::Cron {
            expression: "*/15 9-17 * * MON-FRI".into(),
            time_zone: "UTC".into(),
        };
        // within the 15-minute grid
        assert_eq!(spec.next_after(utc("2026-03-11T09:14:00Z")), utc("2026-03-11T09:15:00Z"));
        // exactly on a grid point 鈫?strictly after 鈫?next point
        assert_eq!(spec.next_after(utc("2026-03-11T09:15:00Z")), utc("2026-03-11T09:30:00Z"));
        // seconds past a grid point 鈫?next point
        assert_eq!(spec.next_after(utc("2026-03-11T09:15:30Z")), utc("2026-03-11T09:30:00Z"));
        // past the last hour of the day 鈫?next allowed day (Thu)
        assert_eq!(spec.next_after(utc("2026-03-11T17:45:00Z")), utc("2026-03-12T09:00:00Z"));
        // after Friday's last slot 鈫?Monday (weekend skipped)
        assert_eq!(spec.next_after(utc("2026-03-13T17:45:00Z")), utc("2026-03-16T09:00:00Z"));
        // midnight rollover
        assert_eq!(spec.next_after(utc("2026-03-11T23:59:30Z")), utc("2026-03-12T09:00:00Z"));
    }

    #[test]
    fn cron_month_names_advance_across_year() {
        let spec = ScheduleSpec::Cron {
            expression: "0 0 1 JAN,MAR *".into(),
            time_zone: "UTC".into(),
        };
        assert_eq!(spec.next_after(utc("2026-02-10T00:00:00Z")), utc("2026-03-01T00:00:00Z"));
        assert_eq!(spec.next_after(utc("2026-03-01T00:00:00Z")), utc("2027-01-01T00:00:00Z"));
    }

    // -- DST -----------------------------------------------------------------

    #[test]
    fn daily_dst_gap_skips_day() {
        // US DST starts 2026-03-08 (02:00 鈫?03:00 local); 02:30 does not exist.
        let spec = ScheduleSpec::Daily {
            local_time: time(2, 30),
            time_zone: "America/New_York".into(),
        };
        // day before the gap still fires (02:30 EST = 07:30Z)
        assert_eq!(spec.next_after(utc("2026-03-06T08:00:00Z")), utc("2026-03-07T07:30:00Z"));
        // Mar 7 02:30 passed 鈫?Mar 8 does not exist 鈫?skip to Mar 9 (02:30 EDT = 06:30Z)
        assert_eq!(spec.next_after(utc("2026-03-07T08:00:00Z")), utc("2026-03-09T06:30:00Z"));
        // from inside the transition day 鈫?also lands on Mar 9
        assert_eq!(spec.next_after(utc("2026-03-08T07:00:00Z")), utc("2026-03-09T06:30:00Z"));
    }

    #[test]
    fn daily_dst_ambiguity_picks_earliest() {
        // US DST ends 2026-11-01 (02:00 EDT 鈫?01:00 EST); 01:30 occurs twice.
        let spec = ScheduleSpec::Daily {
            local_time: time(1, 30),
            time_zone: "America/New_York".into(),
        };
        // from before the repeated hour 鈫?earliest mapping (EDT, 05:30Z)
        assert_eq!(spec.next_after(utc("2026-10-31T20:00:00Z")), utc("2026-11-01T05:30:00Z"));
        assert_eq!(spec.next_after(utc("2026-11-01T00:00:00Z")), utc("2026-11-01T05:30:00Z"));
        // exactly at the earliest mapping 鈫?the second mapping (06:30Z) is NOT
        // an occurrence 鈫?next day
        assert_eq!(spec.next_after(utc("2026-11-01T05:30:00Z")), utc("2026-11-02T06:30:00Z"));
        // between the two mappings 鈫?still next day (only first executes)
        assert_eq!(spec.next_after(utc("2026-11-01T05:45:00Z")), utc("2026-11-02T06:30:00Z"));
    }

    #[test]
    fn cron_dst_gap_and_ambiguity() {
        // gap: 02:30 on 2026-03-08 does not exist 鈫?day skipped
        let gap = ScheduleSpec::Cron {
            expression: "30 2 * * *".into(),
            time_zone: "America/New_York".into(),
        };
        assert_eq!(gap.next_after(utc("2026-03-07T08:00:00Z")), utc("2026-03-09T06:30:00Z"));

        // ambiguity: 01:30 on 2026-11-01 occurs twice 鈫?earliest mapping only
        let amb = ScheduleSpec::Cron {
            expression: "30 1 * * *".into(),
            time_zone: "America/New_York".into(),
        };
        assert_eq!(amb.next_after(utc("2026-11-01T05:20:00Z")), utc("2026-11-01T05:30:00Z"));
        assert_eq!(amb.next_after(utc("2026-11-01T05:45:00Z")), utc("2026-11-02T06:30:00Z"));
    }

    // -- misfire / dedup -----------------------------------------------------

    #[test]
    fn is_misfire_boundaries() {
        assert_eq!(MISFIRE_TOLERANCE_SECS, 60);
        let scheduled = utc("2026-06-01T12:00:00Z");
        // early or on time 鈫?not a misfire
        assert!(!is_misfire(scheduled, scheduled - chrono::Duration::seconds(1)));
        assert!(!is_misfire(scheduled, scheduled));
        assert!(!is_misfire(scheduled, scheduled + chrono::Duration::seconds(59)));
        // exactly +60s 鈫?still inside the tolerance
        assert!(!is_misfire(scheduled, scheduled + chrono::Duration::seconds(60)));
        // one second past the tolerance 鈫?misfire
        assert!(is_misfire(scheduled, scheduled + chrono::Duration::seconds(61)));
        assert!(is_misfire(scheduled, scheduled + chrono::Duration::seconds(3600)));
    }

    #[test]
    fn schedule_dedup_key_is_registration_plus_occurrence() {
        let t = utc("2026-11-12T04:00:00.125Z");
        let key = schedule_dedup_key("reg-1", t);
        // RFC3339, seconds precision, UTC, Z suffix
        assert_eq!(key, "reg-1:2026-11-12T04:00:00Z");
        assert!(key.ends_with('Z'));
        assert!(!key.contains('+'));
        // deterministic 鈥?the key depends only on (registrationId,
        // scheduledAt), never on whether an Execution was created
        // (doc/01 搂6.2.1, doc/03 搂28.2 璁″垝鍙︽寜 (registrationId, scheduledAt) 鍘婚噸)
        assert_eq!(key, schedule_dedup_key("reg-1", t));
        // distinct occurrences 鈫?distinct keys
        assert_ne!(key, schedule_dedup_key("reg-1", t + chrono::Duration::seconds(1)));
        // distinct registrations 鈫?distinct keys
        assert_ne!(key, schedule_dedup_key("reg-2", t));
    }

    // -- validate() ----------------------------------------------------------

    #[test]
    fn validate_boundaries() {
        let anchor = utc("2026-01-01T00:00:00Z");
        // interval period: 59 Err / 60 Ok
        assert!(ScheduleSpec::Interval { anchor_at: anchor, period_secs: 59 }.validate().is_err());
        assert!(ScheduleSpec::Interval { anchor_at: anchor, period_secs: 60 }.validate().is_ok());
        assert!(ScheduleSpec::Interval { anchor_at: anchor, period_secs: 0 }.validate().is_err());

        // time zones must parse as IANA ids
        assert!(ScheduleSpec::Daily {
            local_time: time(9, 0),
            time_zone: "Asia/Shanghai".into()
        }
        .validate()
        .is_ok());
        assert!(ScheduleSpec::Daily {
            local_time: time(9, 0),
            time_zone: "Not/AZone".into()
        }
        .validate()
        .is_err());
        assert!(ScheduleSpec::Daily {
            local_time: time(9, 0),
            time_zone: "".into()
        }
        .validate()
        .is_err());
        assert!(ScheduleSpec::Weekly {
            local_time: time(9, 0),
            weekday: Weekday::Mon,
            time_zone: "Bad/Zone".into()
        }
        .validate()
        .is_err());
        assert!(ScheduleSpec::Weekly {
            local_time: time(9, 0),
            weekday: Weekday::Mon,
            time_zone: "UTC".into()
        }
        .validate()
        .is_ok());

        // cron: expression + time zone
        assert!(ScheduleSpec::Cron {
            expression: "*/15 9-17 * * MON-FRI".into(),
            time_zone: "UTC".into()
        }
        .validate()
        .is_ok());
        assert!(ScheduleSpec::Cron {
            expression: "61 * * * *".into(),
            time_zone: "UTC".into()
        }
        .validate()
        .is_err());
        assert!(ScheduleSpec::Cron {
            expression: "0 0 * * *".into(),
            time_zone: "Bad/Zone".into()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn validate_rejects_unsatisfiable_cron_expressions() {
        // Feb 30 never exists 鈫?the expression would pass syntax checks but
        // panic in next_after() after the bounded scan; reject it up front.
        let err = ScheduleSpec::Cron {
            expression: "0 0 30 2 *".into(),
            time_zone: "UTC".into(),
        }
        .validate()
        .unwrap_err();
        assert!(
            err.contains("30"),
            "error should name the impossible day-of-month, got: {err}"
        );

        // Apr/Jun/Sep/Nov all have at most 30 days 鈫?day 31 impossible
        let err = ScheduleSpec::Cron {
            expression: "0 0 31 4,6,9,11 *".into(),
            time_zone: "UTC".into(),
        }
        .validate()
        .unwrap_err();
        assert!(
            err.contains("31"),
            "error should name the impossible day-of-month, got: {err}"
        );
    }

    #[test]
    fn validate_accepts_satisfiable_cron_expressions() {
        // Feb 29 exists in leap years
        assert!(ScheduleSpec::Cron {
            expression: "0 0 29 2 *".into(),
            time_zone: "UTC".into()
        }
        .validate()
        .is_ok());
        // Jan 31 always exists
        assert!(ScheduleSpec::Cron {
            expression: "0 0 31 1 *".into(),
            time_zone: "UTC".into()
        }
        .validate()
        .is_ok());
        // both dom AND dow restricted 鈫?Vixie OR: any allowed Monday occurs,
        // so the dow side keeps the expression satisfiable even though
        // February has no 30th (the review's `0 0 30 2 * MON` example has
        // 6 fields; the 5-field both-restricted form is `0 0 30 2 MON`)
        assert!(ScheduleSpec::Cron {
            expression: "0 0 30 2 MON".into(),
            time_zone: "UTC".into()
        }
        .validate()
        .is_ok());
        // dow side also saves a 31st-only schedule in 30-day months
        assert!(ScheduleSpec::Cron {
            expression: "0 0 31 4,6,9,11 MON".into(),
            time_zone: "UTC".into()
        }
        .validate()
        .is_ok());
        // the review's literal 6-field example stays invalid (cron5-v1 has
        // no seconds field 鈥?`0 0 30 2 *` is minute hour dom month dow)
        assert!(ScheduleSpec::Cron {
            expression: "0 0 30 2 * MON".into(),
            time_zone: "UTC".into()
        }
        .validate()
        .is_err());
    }

    // -- serde ---------------------------------------------------------------

    #[test]
    fn schedule_spec_serde_camel_case() {
        // daily
        let spec = ScheduleSpec::Daily {
            local_time: time(9, 0),
            time_zone: "Asia/Shanghai".into(),
        };
        let json = serde_json::to_value(&spec).unwrap();
        assert_eq!(json["type"], "daily");
        assert!(json.get("localTime").is_some());
        assert_eq!(json["timeZone"], "Asia/Shanghai");
        let back: ScheduleSpec = serde_json::from_value(json).unwrap();
        assert_eq!(back, spec);

        // weekly (weekday round-trips through chrono's short name)
        let spec = ScheduleSpec::Weekly {
            local_time: time(9, 0),
            weekday: Weekday::Mon,
            time_zone: "UTC".into(),
        };
        let json = serde_json::to_value(&spec).unwrap();
        assert_eq!(json["type"], "weekly");
        assert_eq!(json["weekday"], "Mon");
        let back: ScheduleSpec = serde_json::from_value(json).unwrap();
        assert_eq!(back, spec);

        // interval
        let spec = ScheduleSpec::Interval {
            anchor_at: utc("2026-01-01T00:00:00Z"),
            period_secs: 3600,
        };
        let json = serde_json::to_value(&spec).unwrap();
        assert_eq!(json["type"], "interval");
        assert_eq!(json["periodSecs"], 3600);
        assert!(json.get("anchorAt").is_some());
        let back: ScheduleSpec = serde_json::from_value(json).unwrap();
        assert_eq!(back, spec);

        // cron
        let spec = ScheduleSpec::Cron {
            expression: "0 0 1 1 *".into(),
            time_zone: "UTC".into(),
        };
        let json = serde_json::to_value(&spec).unwrap();
        assert_eq!(json["type"], "cron");
        assert_eq!(json["expression"], "0 0 1 1 *");
        assert_eq!(json["timeZone"], "UTC");
        let back: ScheduleSpec = serde_json::from_value(json).unwrap();
        assert_eq!(back, spec);
    }
}
