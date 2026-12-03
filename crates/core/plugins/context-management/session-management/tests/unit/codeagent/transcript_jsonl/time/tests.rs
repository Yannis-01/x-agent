use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

/// 固定参考时刻：2024-03-01T10:30:00Z 的 epoch 毫秒。
const REF_MILLIS: u64 = 1_709_289_000_000;

fn epoch_millis(time: SystemTime) -> u64 {
    u64::try_from(time.duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

#[test]
fn parse_iso8601_zulu_and_offsets() {
    assert_eq!(
        parse_iso8601_millis("2024-03-01T10:30:00Z"),
        Some(REF_MILLIS)
    );
    // 同一时刻的 +08:00 写法。
    assert_eq!(
        parse_iso8601_millis("2024-03-01T18:30:00+08:00"),
        Some(REF_MILLIS)
    );
    // 毫秒位保留。
    assert_eq!(
        parse_iso8601_millis("2024-03-01T10:30:00.123Z"),
        Some(REF_MILLIS + 123)
    );
}

#[test]
fn parse_iso8601_rejects_garbage() {
    for input in ["", "yesterday", "2024-13-01T00:00:00Z"] {
        assert_eq!(parse_iso8601_millis(input), None, "{input:?}");
    }
}

#[test]
fn now_iso8601_round_trips_at_millisecond_precision() {
    let rendered = now_iso8601();
    assert!(rendered.ends_with('Z'), "{rendered}");
    let parsed = parse_iso8601_millis(&rendered).expect("now_iso8601 must parse back");
    let now = epoch_millis(SystemTime::now());
    assert!(
        parsed.abs_diff(now) < 2_000,
        "parsed {parsed} vs now {now}: {rendered}"
    );
}

#[test]
fn now_iso8601_has_fixed_utc_millisecond_shape() {
    let rendered = now_iso8601();
    assert_eq!(rendered.len(), 24, "{rendered}");
    let bytes = rendered.as_bytes();
    for (index, expected) in [
        (4, b'-'),
        (7, b'-'),
        (10, b'T'),
        (13, b':'),
        (16, b':'),
        (19, b'.'),
        (23, b'Z'),
    ] {
        assert_eq!(bytes[index], expected, "{rendered}");
    }
    for index in (0..24).filter(|index| !matches!(index, 4 | 7 | 10 | 13 | 16 | 19 | 23)) {
        assert!(bytes[index].is_ascii_digit(), "{rendered}");
    }
}

#[test]
fn format_iso8601_renders_known_instants() {
    assert_eq!(format_iso8601(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(format_iso8601(REF_MILLIS + 123), "2024-03-01T10:30:00.123Z");
    // 毫秒恒 3 位：进位到下一秒由整除 / 取余处理，不会出现 ".1000"。
    assert_eq!(format_iso8601(REF_MILLIS + 999), "2024-03-01T10:30:00.999Z");
    assert_eq!(
        format_iso8601(REF_MILLIS + 1_000),
        "2024-03-01T10:30:01.000Z"
    );
    // 日界：2024-02-29（闰日）的最后一毫秒与下一毫秒。
    assert_eq!(
        format_iso8601(1_709_251_199_999),
        "2024-02-29T23:59:59.999Z"
    );
    assert_eq!(
        format_iso8601(1_709_251_200_000),
        "2024-03-01T00:00:00.000Z"
    );
}

#[test]
fn parse_iso8601_accepts_offset_spellings() {
    // 2024-03-01T12:00:00Z 的各种等价写法。
    const UTC_NOON: u64 = 1_709_294_400_000;
    for input in [
        "2024-03-01T12:00:00Z",
        "2024-03-01T12:00:00z",
        "2024-03-01T12:00:00+00:00",
        "2024-03-01T12:00:00-00:00",
        "2024-03-01T07:00:00-05:00",
        "2024-03-01T07:00:00-0500",
        "2024-03-01T07:00:00-05",
        "2024-03-01T20:00:00+08:00",
        "2024-03-01T20:00:00+0800",
        "2024-03-01T20:00:00+08",
    ] {
        assert_eq!(parse_iso8601_millis(input), Some(UTC_NOON), "{input}");
    }
}

#[test]
fn parse_iso8601_truncates_fractional_seconds_to_milliseconds() {
    assert_eq!(
        parse_iso8601_millis("2024-03-01T10:30:00.1Z"),
        Some(REF_MILLIS + 100)
    );
    assert_eq!(
        parse_iso8601_millis("2024-03-01T10:30:00.12Z"),
        Some(REF_MILLIS + 120)
    );
    assert_eq!(
        parse_iso8601_millis("2024-03-01T10:30:00.1234Z"),
        Some(REF_MILLIS + 123)
    );
    assert_eq!(
        parse_iso8601_millis("2024-03-01T10:30:00.123456789Z"),
        Some(REF_MILLIS + 123)
    );
    // 超过 9 位、小数点后没有数字、或用逗号作小数分隔符，均不接受。
    for input in [
        "2024-03-01T10:30:00.1234567890Z",
        "2024-03-01T10:30:00.Z",
        "2024-03-01T10:30:00,.5Z",
    ] {
        assert_eq!(parse_iso8601_millis(input), None, "{input}");
    }
}

#[test]
fn parse_iso8601_validates_calendar_fields() {
    // 闰日：2024 接受；2023 与 2100（世纪年非闰）拒绝。
    assert_eq!(
        parse_iso8601_millis("2024-02-29T00:00:00Z"),
        Some(1_709_164_800_000)
    );
    for input in [
        "2023-02-29T00:00:00Z",
        "2100-02-29T00:00:00Z",
        "2024-04-31T00:00:00Z",
        "2024-00-10T00:00:00Z",
        "2024-13-01T00:00:00Z",
        "2024-01-00T00:00:00Z",
        "2024-01-32T00:00:00Z",
        "2024-01-01T24:00:00Z",
        "2024-01-01T00:60:00Z",
        "2024-01-01T00:00:60Z",
        "2024-01-01T00:00:00+24:00",
        "2024-01-01T00:00:00+00:60",
        // 时区的时 / 分都必须恰好两位。
        "2024-01-01T00:00:00+8:00",
        "2024-01-01T00:00:00+08:0",
    ] {
        assert_eq!(parse_iso8601_millis(input), None, "{input}");
    }
}

#[test]
fn parse_iso8601_requires_zone_and_exact_shape() {
    for input in [
        "2024-03-01T10:30:00",   // 缺时区
        "2024-03-01T10:30:00Z ", // 尾部空白
        "2024-03-01T10:30:00ZZ",
        "2024-03-01T10:30:00Z+00:00",
        "2024-03-01T10:30:00.123", // 小数秒后缺时区
        "2024-03-01 10:30:00Z",    // 分隔符必须是 T
        "2024-03-01t10:30:00Z",
        "2024-03-01T10:30Z", // 缺秒
        "20240301T103000Z",  // 缺分隔符
        "2024/03/01T10:30:00Z",
        "2024-03-01T10-30-00Z",
        "123-03-01T10:30:00Z", // 年必须恰好 4 位
        "12345-03-01T10:30:00Z",
        "2024-3-01T10:30:00Z",
        "２０２４-03-01T10:30:00Z", // 全角数字不是 ASCII 数字
        "2024-03-01T10:30:00+0800extra",
        "2024-03-01T10:30:00 GMT",
    ] {
        assert_eq!(parse_iso8601_millis(input), None, "{input}");
    }
}

#[test]
fn parse_iso8601_rejects_times_before_the_unix_epoch() {
    // 返回值是 u64：早于 1970-01-01T00:00:00Z 的时刻无法表示。
    assert_eq!(parse_iso8601_millis("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(parse_iso8601_millis("1970-01-01T00:00:00.001Z"), Some(1));
    assert_eq!(parse_iso8601_millis("1970-01-01T01:00:00+01:00"), Some(0));
    for input in [
        "1969-12-31T23:59:59Z",
        "1970-01-01T00:30:00+01:00", // 换算后早于 epoch
        "0000-01-01T00:00:00Z",
    ] {
        assert_eq!(parse_iso8601_millis(input), None, "{input}");
    }
}

#[test]
fn parse_iso8601_matches_known_epoch_anchors_across_centuries() {
    for (input, expected) in [
        ("1999-12-31T23:59:59Z", 946_684_799_000),
        ("2000-02-29T12:00:00Z", 951_825_600_000), // 400 年闰年
        ("2024-01-01T00:00:00Z", 1_704_067_200_000),
        ("2100-03-01T00:00:00Z", 4_107_542_400_000), // 2100 非闰年
    ] {
        assert_eq!(parse_iso8601_millis(input), Some(expected), "{input}");
    }
}

#[test]
fn civil_conversions_agree_with_an_independent_calendar_over_four_hundred_years() {
    // 测试内独立的月长规则，不复用被测代码的 days_in_month。
    fn month_length(year: i64, month: i64) -> i64 {
        match month {
            4 | 6 | 9 | 11 => 30,
            2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
            2 => 28,
            _ => 31,
        }
    }

    assert_eq!(days_from_civil(1970, 1, 1), 0);
    let (mut year, mut month, mut day) = (1970_i64, 1_i64, 1_i64);
    // 一个完整 400 年周期：途经 2000（闰）、2100 / 2200 / 2300（非闰）。
    for days in 0..146_097_i64 {
        assert_eq!(civil_from_days(days), (year, month, day), "day {days}");
        assert_eq!(days_from_civil(year, month, day), days);
        day += 1;
        if day > month_length(year, month) {
            day = 1;
            month += 1;
            if month > 12 {
                month = 1;
                year += 1;
            }
        }
    }

    // 1970 之前的日期用负天数表示。
    assert_eq!(civil_from_days(-1), (1969, 12, 31));
    assert_eq!(days_from_civil(1969, 12, 31), -1);
    assert_eq!(civil_from_days(-719_162), (1, 1, 1));
    assert_eq!(civil_from_days(-719_528), (0, 1, 1));
}
