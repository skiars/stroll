use std::{
    borrow::Cow,
    time::{SystemTime, UNIX_EPOCH},
};

use rust_i18n::t;

pub(super) const SECONDS_PER_DAY: i64 = 24 * 60 * 60;

pub(super) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub(super) fn relative_age(seconds: i64) -> Cow<'static, str> {
    let minutes = seconds.max(0) / 60;
    let days = seconds / SECONDS_PER_DAY;
    match minutes {
        0 => t!("git.blame_now"),
        1..60 => t!("git.blame_minutes", count = minutes),
        60..1440 => t!("git.blame_hours", count = minutes / 60),
        _ => match days {
            1..30 => t!("git.blame_days", count = days),
            30..60 => t!("git.blame_month"),
            60..365 => t!("git.blame_months", count = (days / 30).min(11)),
            365..730 => t!("git.blame_year"),
            _ => t!("git.blame_years", count = days / 365),
        },
    }
}
