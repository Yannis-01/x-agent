//! transcript-jsonl 的 ISO 8601 时间戳 ↔ epoch 毫秒转换。
//!
//! 不依赖 chrono / time：公历日期与"自 1970-01-01 起的天数"互换采用 Howard Hinnant 的
//! `days_from_civil` / `civil_from_days` 算法，解析器按固定格式手写。
//! 本模块只做纯算术，除 [`now_iso8601`] 读取系统时钟外不触碰任何外部状态。

use std::time::{SystemTime, UNIX_EPOCH};

/// 当前 UTC 时刻，固定格式 `YYYY-MM-DDTHH:MM:SS.mmmZ`（恒 3 位毫秒）。
///
/// 系统时钟早于 1970-01-01 时按 epoch（`1970-01-01T00:00:00.000Z`）输出。
pub fn now_iso8601() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    format_iso8601(millis)
}

/// 把 epoch 毫秒格式化为 `YYYY-MM-DDTHH:MM:SS.mmmZ`。
fn format_iso8601(millis: u64) -> String {
    let seconds_of_day = (millis / 1_000) % 86_400;
    // u64 毫秒对应的天数上限约 2.1e14，远小于 i64::MAX，转换不会截断。
    let (year, month, day) = civil_from_days((millis / 86_400_000) as i64);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        seconds_of_day / 3_600,
        seconds_of_day / 60 % 60,
        seconds_of_day % 60,
        millis % 1_000,
    )
}

/// 解析 ISO 8601 时间戳为 epoch 毫秒。
///
/// 接受 `YYYY-MM-DDTHH:MM:SS` + 可选小数秒（`.` 后 1–9 位，截断到毫秒）+ 必须存在的时区
/// （`Z` / `z` 或 `±HH:MM` / `±HHMM` / `±HH`）。校验月 1–12、日 1–当月天数（含闰年）、
/// 时 0–23、分 / 秒 0–59，年必须恰好 4 位；其余形态一律返回 `None`。
/// 返回值为 `u64`，早于 1970-01-01T00:00:00Z 的时刻同样返回 `None`。
pub fn parse_iso8601_millis(s: &str) -> Option<u64> {
    let bytes = s.as_bytes();
    // 固定宽度前缀 `YYYY-MM-DDTHH:MM:SS` 共 19 字节。
    if bytes.len() < 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year = decimal_digits(&bytes[0..4])?;
    let month = decimal_digits(&bytes[5..7])?;
    let day = decimal_digits(&bytes[8..10])?;
    let hour = decimal_digits(&bytes[11..13])?;
    let minute = decimal_digits(&bytes[14..16])?;
    let second = decimal_digits(&bytes[17..19])?;
    if !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }

    let (millis, rest) = parse_fraction(&bytes[19..])?;
    let offset_seconds = parse_zone(rest)?;
    let local_seconds =
        days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second;
    let utc_seconds = u64::try_from(local_seconds - offset_seconds).ok()?;
    Some(utc_seconds * 1_000 + millis)
}

/// 可选小数秒：接受 1–9 位，毫秒只取前三位（不足补零），不做四舍五入。
fn parse_fraction(rest: &[u8]) -> Option<(u64, &[u8])> {
    if rest.first() != Some(&b'.') {
        return Some((0, rest));
    }
    let digits = &rest[1..];
    let fraction_len = digits
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if !(1..=9).contains(&fraction_len) {
        return None;
    }
    let millis = (0..3).fold(0, |value, index| {
        let digit = if index < fraction_len {
            digits[index]
        } else {
            b'0'
        };
        value * 10 + u64::from(digit - b'0')
    });
    Some((millis, &digits[fraction_len..]))
}

/// 解析时区：`Z` / `z` 为 0；`±HH:MM` / `±HHMM` / `±HH` 为相对 UTC 的偏移秒数（东为正）。
/// 时、分必须各为恰好两位数字且分别不超过 23 / 59。
fn parse_zone(rest: &[u8]) -> Option<i64> {
    match rest {
        [b'Z'] | [b'z'] => Some(0),
        [sign @ (b'+' | b'-'), digits @ ..] => {
            let (hour, minute) = match digits {
                [_, _, b':', _, _] => (&digits[..2], Some(&digits[3..])),
                [_, _, _, _] => (&digits[..2], Some(&digits[2..])),
                [_, _] => (&digits[..2], None),
                _ => return None,
            };
            signed_offset(*sign, hour, minute)
        }
        _ => None,
    }
}

/// 由符号位与两位时、两位分（可缺省）拼出偏移秒数。
fn signed_offset(sign: u8, hour: &[u8], minute: Option<&[u8]>) -> Option<i64> {
    let hour = decimal_digits(hour)?;
    let minute = match minute {
        Some(digits) => decimal_digits(digits)?,
        None => 0,
    };
    if hour > 23 || minute > 59 {
        return None;
    }
    let magnitude = hour * 3_600 + minute * 60;
    Some(if sign == b'+' { magnitude } else { -magnitude })
}

/// 解析 1–18 位 ASCII 十进制数字串；含非数字或超长时返回 `None`。
fn decimal_digits(bytes: &[u8]) -> Option<i64> {
    if bytes.is_empty() || bytes.len() > 18 || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(
        bytes
            .iter()
            .fold(0, |value, byte| value * 10 + i64::from(byte - b'0')),
    )
}

/// `year` 年 `month` 月的天数；`month` 不在 1–12 内时为 0。
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// 格里高利历闰年：能被 4 整除且不被 100 整除，或能被 400 整除。
fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// 公历日期 → 自 1970-01-01 起的天数（可为负）。
///
/// Howard Hinnant 的 `days_from_civil`；`month` 为 1–12，`day` 从 1 起。整数除法向零截断，
/// 负年份分支因此与原算法一致。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let day_of_year = (153 * if month > 2 { month - 3 } else { month + 9 } + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// 自 1970-01-01 起的天数 → 公历 `(年, 月, 日)`；Howard Hinnant 的 `civil_from_days`。
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/transcript_jsonl/time/tests.rs"]
mod tests;
