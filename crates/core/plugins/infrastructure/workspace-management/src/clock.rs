//! ISO 8601（UTC，毫秒精度）时间戳。

use std::time::{SystemTime, UNIX_EPOCH};

const DAY_MILLIS: u64 = 24 * 60 * 60 * 1000;

/// 当前 UTC 时间，格式为 `YYYY-MM-DDTHH:MM:SS.mmmZ`。
pub(crate) fn now() -> String {
    format(SystemTime::now())
}

/// 把时刻格式化为 `YYYY-MM-DDTHH:MM:SS.mmmZ`；早于 Unix 纪元的时刻按纪元处理。
pub(crate) fn format(time: SystemTime) -> String {
    let millis = time.duration_since(UNIX_EPOCH).map_or(0, |elapsed| {
        u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
    });
    let (year, month, day) =
        civil_from_days(i64::try_from(millis / DAY_MILLIS).unwrap_or(i64::MAX));
    let time_of_day = millis % DAY_MILLIS;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        time_of_day / 3_600_000,
        time_of_day / 60_000 % 60,
        time_of_day / 1_000 % 60,
        time_of_day % 1_000
    )
}

/// 自 1970-01-01 起的天数换算为公历年月日。
fn civil_from_days(days: i64) -> (i64, u64, u64) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = (shifted - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_pointer = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_pointer + 2) / 5 + 1;
    let month = if month_pointer < 10 {
        month_pointer + 3
    } else {
        month_pointer - 9
    };
    let year = year_of_era as i64 + era * 400;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
#[path = "../tests/unit/clock/mod.rs"]
mod tests;
