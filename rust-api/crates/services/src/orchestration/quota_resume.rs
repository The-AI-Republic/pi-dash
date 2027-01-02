#![forbid(unsafe_code)]

//! When to resume an issue whose run failed on a provider quota or credit
//! limit (PDASHOSS01-512).
//!
//! The failure policy used to stop the clock on `agent_error.provider_quota_limit`
//! and wait for a person to press Re-tick, though the provider usually says
//! when the limit resets. The clock now queues one free entry timed for the
//! reset instead (see `clock::apply_failure_policy`). This module turns the
//! failure text into that time.
//!
//! The reset text comes from [`quota_context`], which reads the enriched
//! `Resets at:` header or extracts it from the raw provider error, and keeps
//! the provider's own wording: an ISO-8601 instant (epochs are converted
//! there), a relative `in 4 days 2 hours`, or a wall-clock time such as
//! `Dec 13, 2am (UTC)` or `3pm (America/Los_Angeles)`. A wall-clock time is
//! only trusted when it names its time zone; `3:05 PM` alone could be any of
//! 26 hours, so it is treated as unknown. An unknown or implausible reset
//! falls back to a capped backoff, and the attempts are bounded so an
//! account that never recovers ends on the repeated-failure stop.

use std::str::FromStr;
use std::sync::OnceLock;

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, TimeZone, Utc, Weekday};
use chrono_tz::Tz;
use regex::Regex;

use opendash_types::runner_runs::{quota_context, RunFailureReason, FAILURE_STREAK_WINDOW};

/// Backoff when the reset time is unknown, by attempt (the failure streak,
/// the failed run included): 1 h, 4 h, then 12 h for every later attempt.
pub const QUOTA_RESUME_BACKOFF_SECONDS: [i64; 3] = [3_600, 4 * 3_600, 12 * 3_600];

/// Consecutive quota failures that still auto-resume. The next one stops
/// the clock with `repeated_failure` (Re-tick re-arms it). Six attempts span
/// about two days on the unknown-reset backoff. Must stay within
/// `FAILURE_STREAK_WINDOW` so the streak can count past it.
pub const QUOTA_RESUME_MAX_ATTEMPTS: u32 = 6;
const _: () = assert!(QUOTA_RESUME_MAX_ATTEMPTS < FAILURE_STREAK_WINDOW);

/// Slack after a known reset, so the resumed run does not race the
/// provider's own clock.
pub const QUOTA_RESUME_GRACE_SECONDS: i64 = 300;

/// A reported reset further out than this is treated as unknown.
pub const QUOTA_RESUME_HORIZON_DAYS: i64 = 35;

/// When the clock resumes the issue, and whether that time came from the
/// provider's reset (`true`) or the backoff (`false`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaResume {
    pub at: DateTime<Utc>,
    pub reset_known: bool,
}

/// The reason this policy applies to.
pub fn is_quota_reason(reason: &str) -> bool {
    RunFailureReason::from_value(reason) == Some(RunFailureReason::AgentProviderQuota)
}

/// The resume plan for a quota failure with `detail` (the run's error) at
/// failure streak `streak`, or `None` once the attempts are used up.
pub fn plan_quota_resume(detail: &str, streak: u32, now: DateTime<Utc>) -> Option<QuotaResume> {
    if streak > QUOTA_RESUME_MAX_ATTEMPTS {
        return None;
    }
    let reset = quota_context(detail)
        .resets_at
        .and_then(|text| parse_quota_reset(&text, now));
    Some(match reset {
        Some(reset) => QuotaResume {
            at: reset + Duration::seconds(QUOTA_RESUME_GRACE_SECONDS),
            reset_known: true,
        },
        None => {
            let step = (streak.max(1) as usize - 1).min(QUOTA_RESUME_BACKOFF_SECONDS.len() - 1);
            QuotaResume {
                at: now + Duration::seconds(QUOTA_RESUME_BACKOFF_SECONDS[step]),
                reset_known: false,
            }
        }
    })
}

/// The reset instant the provider's `text` names, resolved against `now`.
/// `None` when the text has no time zone, cannot be read, is not in the
/// future, or lies beyond [`QUOTA_RESUME_HORIZON_DAYS`].
pub fn parse_quota_reset(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let reset = parse_instant(text)
        .or_else(|| parse_relative(text, now))
        .or_else(|| parse_wall_clock(text, now))?;
    (reset > now && reset <= now + Duration::days(QUOTA_RESUME_HORIZON_DAYS)).then_some(reset)
}

fn parse_instant(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

fn relative_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // No trailing `\b`: compact times (`97h55m28s`) put the next number
        // right after a unit. `parse_relative` rejects a unit followed by a
        // letter instead, so `5mo` or `3 months` still read as unknown.
        Regex::new(r"(?i)(\d+)\s*(days?|d|hours?|hrs?|h|minutes?|mins?|m|seconds?|secs?|s)")
            .expect("relative reset pattern compiles")
    })
}

/// `in 4 days 2 hours`, `2 hours`, `1h 30m`, `97h55m28s`: a sum of
/// number-unit pairs with nothing else beside them but `in`, commas and
/// `and`.
fn parse_relative(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let mut total = 0i64;
    let mut rest = String::new();
    let mut last = 0;
    for caps in relative_re().captures_iter(text) {
        let whole = caps.get(0)?;
        if text[whole.end()..]
            .chars()
            .next()
            .is_some_and(char::is_alphabetic)
        {
            return None;
        }
        rest.push_str(&text[last..whole.start()]);
        rest.push(' ');
        last = whole.end();
        let count: i64 = caps[1].parse().ok()?;
        let unit = caps[2].to_ascii_lowercase();
        let seconds = match unit.chars().next()? {
            'd' => 86_400,
            'h' => 3_600,
            'm' => 60,
            _ => 1,
        };
        total = total.checked_add(count.checked_mul(seconds)?)?;
    }
    if last == 0 {
        return None;
    }
    rest.push_str(&text[last..]);
    for part in rest.split_whitespace() {
        let part = part.trim_matches(',');
        if !part.is_empty() && !matches!(part.to_ascii_lowercase().as_str(), "in" | "and") {
            return None;
        }
    }
    now.checked_add_signed(Duration::try_seconds(total)?)
}

fn wall_clock_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?ix)^
            (?:(?P<wd>mon|tue|wed|thu|fri|sat|sun)[a-z]*\.?,?\s*)?
            (?:
                (?P<mon>jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?\s+
                (?P<day>\d{1,2})(?:st|nd|rd|th)?,?\s*
                (?:(?P<year>\d{4}),?\s*)?
            )?
            (?:
                (?:at\s+)?
                (?P<hour>\d{1,2})(?::(?P<minute>\d{2}))?\s*
                (?P<ampm>am|pm|a\.m\.|p\.m\.)?
            )?
            $",
        )
        .expect("wall-clock reset pattern compiles")
    })
}

/// Split `Dec 13, 2am (UTC)` into `Dec 13, 2am` and its zone. The zone is
/// a trailing `(Area/City)` / `(UTC)`, or a bare trailing `UTC` / `GMT`.
fn split_zone(text: &str) -> Option<(&str, Tz)> {
    let text = text.trim();
    if let Some(open) = text.rfind('(') {
        if text.ends_with(')') {
            let zone = text[open + 1..text.len() - 1].trim();
            return Some((text[..open].trim(), zone_named(zone)?));
        }
    }
    let (head, last) = text.rsplit_once(char::is_whitespace)?;
    if matches!(last.to_ascii_uppercase().as_str(), "UTC" | "GMT" | "Z") {
        return Some((head.trim(), Tz::UTC));
    }
    None
}

fn zone_named(zone: &str) -> Option<Tz> {
    match zone.to_ascii_uppercase().as_str() {
        "UTC" | "GMT" | "Z" => Some(Tz::UTC),
        _ => Tz::from_str(zone).ok(),
    }
}

fn month_number(name: &str) -> Option<u32> {
    let months = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let lower = name.to_ascii_lowercase();
    months
        .iter()
        .position(|month| lower.starts_with(month))
        .map(|index| index as u32 + 1)
}

fn weekday_named(name: &str) -> Option<Weekday> {
    let lower = name.to_ascii_lowercase();
    [
        ("mon", Weekday::Mon),
        ("tue", Weekday::Tue),
        ("wed", Weekday::Wed),
        ("thu", Weekday::Thu),
        ("fri", Weekday::Fri),
        ("sat", Weekday::Sat),
        ("sun", Weekday::Sun),
    ]
    .into_iter()
    .find(|(prefix, _)| lower.starts_with(prefix))
    .map(|(_, day)| day)
}

fn local_instant(tz: Tz, date: NaiveDate, time: NaiveTime) -> Option<DateTime<Utc>> {
    tz.from_local_datetime(&date.and_time(time))
        .earliest()
        .map(|at| at.with_timezone(&Utc))
}

/// A wall-clock reset with an explicit zone: `[weekday] [Mon day[, year]]
/// [time]`, at least one of them. A missing year is the next occurrence; a
/// time alone is the next time the clock shows it.
fn parse_wall_clock(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let (body, tz) = split_zone(text)?;
    let caps = wall_clock_re().captures(body.trim())?;
    let weekday = caps.name("wd").and_then(|m| weekday_named(m.as_str()));
    let month = caps.name("mon").and_then(|m| month_number(m.as_str()));
    let hour = caps.name("hour");
    if weekday.is_none() && month.is_none() && hour.is_none() {
        return None;
    }
    let time = match hour {
        Some(hour) => {
            let hour: u32 = hour.as_str().parse().ok()?;
            let minute: u32 = caps
                .name("minute")
                .map_or(Some(0), |m| m.as_str().parse().ok())?;
            let ampm = caps.name("ampm").map(|m| m.as_str().to_ascii_lowercase());
            if ampm.is_none() && caps.name("minute").is_none() {
                // A bare number (`Dec 13 2`) is not a time.
                return None;
            }
            let hour = match ampm.as_deref().map(|value| value.starts_with('p')) {
                Some(pm) => {
                    if !(1..=12).contains(&hour) {
                        return None;
                    }
                    (hour % 12) + if pm { 12 } else { 0 }
                }
                None => hour,
            };
            NaiveTime::from_hms_opt(hour, minute, 0)?
        }
        None => NaiveTime::MIN,
    };
    let today = now.with_timezone(&tz).date_naive();
    if let Some(month) = month {
        let day: u32 = caps.name("day")?.as_str().parse().ok()?;
        if let Some(year) = caps.name("year") {
            let year: i32 = year.as_str().parse().ok()?;
            return local_instant(tz, NaiveDate::from_ymd_opt(year, month, day)?, time);
        }
        // No year: this year's date unless it has already gone by, then
        // next year's.
        for year in [today.year(), today.year() + 1] {
            let Some(date) = NaiveDate::from_ymd_opt(year, month, day) else {
                continue;
            };
            let at = local_instant(tz, date, time)?;
            if at > now {
                return Some(at);
            }
        }
        return None;
    }
    // A weekday, a time, or both: the first matching moment after now.
    for offset in 0..=7 {
        let date = today + Duration::days(offset);
        if weekday.is_some_and(|day| date.weekday() != day) {
            continue;
        }
        let at = local_instant(tz, date, time)?;
        if at > now {
            return Some(at);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        // A Monday.
        "2026-06-01T12:00:00Z".parse().expect("frozen now parses")
    }

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().expect("timestamp parses")
    }

    #[test]
    fn known_resets_resolve_to_the_instant_they_name() {
        let cases = [
            ("2026-06-03T00:00:00Z", "2026-06-03T00:00:00Z"),
            ("2026-06-03T00:00:00+00:00", "2026-06-03T00:00:00Z"),
            ("in 4 days 2 hours", "2026-06-05T14:00:00Z"),
            ("2 hours", "2026-06-01T14:00:00Z"),
            ("in 1h 30m", "2026-06-01T13:30:00Z"),
            ("in 3 hours and 15 minutes", "2026-06-01T15:15:00Z"),
            ("Jun 2, 2am (UTC)", "2026-06-02T02:00:00Z"),
            ("Jun 20, 2am (UTC)", "2026-06-20T02:00:00Z"),
            ("Jun 1st, 2026 3:05 PM (UTC)", "2026-06-01T15:05:00Z"),
            // 3pm Los Angeles (PDT, UTC-7) is 22:00 UTC, still today.
            ("3pm (America/Los_Angeles)", "2026-06-01T22:00:00Z"),
            // 9am UTC has passed today: tomorrow.
            ("9am UTC", "2026-06-02T09:00:00Z"),
            ("14:30 (UTC)", "2026-06-01T14:30:00Z"),
            // A weekday: the next one (today is Monday).
            ("Wednesday (UTC)", "2026-06-03T00:00:00Z"),
            ("Monday 9am (UTC)", "2026-06-08T09:00:00Z"),
        ];
        for (text, want) in cases {
            assert_eq!(parse_quota_reset(text, now()), Some(at(want)), "{text}");
        }
    }

    /// OPENDASH-524: compact provider times (Antigravity's
    /// `Resets in 94h38m9s`).
    #[test]
    fn compact_relative_resets_resolve() {
        let cases = [
            ("in 97h55m28s", "2026-06-05T13:55:28Z"),
            ("in 2h9m4s", "2026-06-01T14:09:04Z"),
            ("in 56m46s", "2026-06-01T12:56:46Z"),
            ("in 46s", "2026-06-01T12:00:46Z"),
            ("94h38m9s", "2026-06-05T10:38:09Z"),
            ("in 1d2h", "2026-06-02T14:00:00Z"),
        ];
        for (text, want) in cases {
            assert_eq!(parse_quota_reset(text, now()), Some(at(want)), "{text}");
        }
    }

    #[test]
    fn compact_times_with_stray_letters_stay_unknown() {
        for text in ["in 2hx", "in 5mo", "in 3 months", "in 2h9q"] {
            assert_eq!(parse_quota_reset(text, now()), None, "{text:?}");
        }
    }

    #[test]
    fn plan_reads_the_antigravity_notice() {
        let detail = "antigravity: ⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 94h38m9s.";
        let plan = plan_quota_resume(detail, 1, now()).expect("plan");
        assert!(plan.reset_known);
        assert_eq!(plan.at, at("2026-06-05T10:43:09Z"));
    }

    #[test]
    fn the_issue_example_resolves_the_day_before() {
        // PDASHOSS01-512: "resets Dec 13, 2am (UTC)".
        assert_eq!(
            parse_quota_reset("Dec 13, 2am (UTC)", at("2026-12-12T10:00:00Z")),
            Some(at("2026-12-13T02:00:00Z"))
        );
    }

    #[test]
    fn a_dateless_reset_already_gone_by_this_year_is_next_year() {
        assert_eq!(
            parse_quota_reset("May 30, 2am (UTC)", now()),
            None,
            "next year's May 30 is past the horizon"
        );
        let late = at("2026-12-30T12:00:00Z");
        assert_eq!(
            parse_quota_reset("Jan 2, 2am (UTC)", late),
            Some(at("2027-01-02T02:00:00Z"))
        );
    }

    #[test]
    fn unreadable_zoneless_past_or_far_resets_are_unknown() {
        for text in [
            "",
            "soon",
            "3:05 PM",
            "5pm",
            "Monday",
            "Dec 1st, 2026 3:05 PM",
            "3pm (Mars/Olympus_Mons)",
            "in a while",
            "4 days ago",
            "2026-05-01T00:00:00Z",
            "2027-06-01T00:00:00Z",
            "in 90 days",
            "13pm (UTC)",
            "Dec 13 2 (UTC)",
        ] {
            assert_eq!(parse_quota_reset(text, now()), None, "{text:?}");
        }
    }

    #[test]
    fn plan_uses_the_reset_plus_grace_when_known() {
        let plan = plan_quota_resume("usage limit reached; resets Jun 2, 2am (UTC)", 1, now());
        assert_eq!(
            plan,
            Some(QuotaResume {
                at: at("2026-06-02T02:05:00Z"),
                reset_known: true,
            })
        );
    }

    #[test]
    fn plan_reads_the_enriched_header() {
        let detail = "Provider quota limit: The Claude account on runner \"r1\"; resets at Jun 2, 2am (UTC).\nProvider: Claude\nRunner: r1\nResets at: Jun 2, 2am (UTC)\nProvider message: You've hit your limit\n\nRaw agent error:\nYou've hit your limit";
        let plan = plan_quota_resume(detail, 1, now()).expect("plan");
        assert!(plan.reset_known);
        assert_eq!(plan.at, at("2026-06-02T02:05:00Z"));
    }

    #[test]
    fn plan_backs_off_when_the_reset_is_unknown_and_gives_up_after_the_cap() {
        let detail = "Your credit balance is too low";
        let hours: Vec<i64> = (0..=QUOTA_RESUME_MAX_ATTEMPTS)
            .map(|streak| {
                let plan = plan_quota_resume(detail, streak, now()).expect("within the cap");
                assert!(!plan.reset_known);
                (plan.at - now()).num_hours()
            })
            .collect();
        assert_eq!(hours, vec![1, 1, 4, 12, 12, 12, 12]);
        assert_eq!(
            plan_quota_resume(detail, QUOTA_RESUME_MAX_ATTEMPTS + 1, now()),
            None
        );
    }

    #[test]
    fn only_the_quota_reason_qualifies() {
        assert!(is_quota_reason("agent_error.provider_quota_limit"));
        assert!(!is_quota_reason(
            "agent_error.provider_capacity_or_rate_limit"
        ));
        assert!(!is_quota_reason("agent_error.provider_auth_or_access"));
        assert!(!is_quota_reason(""));
    }
}
