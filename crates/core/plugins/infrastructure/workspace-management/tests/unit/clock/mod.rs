use crate::clock;
use std::time::{Duration, UNIX_EPOCH};

#[test]
fn formats_epoch_and_millisecond_precision() {
    assert_eq!(clock::format(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
    assert_eq!(
        clock::format(UNIX_EPOCH + Duration::from_millis(86_400_001)),
        "1970-01-02T00:00:00.001Z"
    );
}

#[test]
fn crosses_leap_days_and_year_boundaries() {
    let day = Duration::from_secs(24 * 60 * 60);
    // 2024-02-29 存在，2023-02-29 不存在：2024-03-01 是 2024-02-28 之后的第一天。
    let leap_day = UNIX_EPOCH + day * 19_782;
    assert!(clock::format(leap_day).starts_with("2024-02-29T"));
    assert!(clock::format(UNIX_EPOCH + day * 19_781).starts_with("2024-02-28T"));
    assert!(clock::format(UNIX_EPOCH + day * 19_783).starts_with("2024-03-01T"));
}

#[test]
fn before_epoch_is_clamped_to_epoch() {
    assert_eq!(
        clock::format(UNIX_EPOCH - Duration::from_millis(1)),
        "1970-01-01T00:00:00.000Z"
    );
}
