use std::ops::Range;

use crate::NANOS_PER_DAY;

pub(crate) fn day(time_unix_nano: u64) -> String {
    day_name(time_unix_nano / NANOS_PER_DAY)
}

pub(crate) fn day_name(days_since_epoch: u64) -> String {
    let (year, month, day) = civil_from_days(days_since_epoch.cast_signed());
    format!("{year:04}-{month:02}-{day:02}")
}

/// Day number of a `YYYY-MM-DD` file stem, `None` for anything `day_name` would not write.
pub(crate) fn day_index(stem: &str) -> Option<u64> {
    let bytes = stem.as_bytes();
    let shaped = bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, byte)| match i {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    if !shaped {
        return None;
    }
    let part = |range: Range<usize>| stem[range].parse::<i64>().ok();
    let days = days_from_civil(part(0..4)?, part(5..7)?, part(8..10)?);
    let index = u64::try_from(days).ok()?;
    (day_name(index) == stem).then_some(index)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days_since_epoch: i64) -> (i64, i64, i64) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}
