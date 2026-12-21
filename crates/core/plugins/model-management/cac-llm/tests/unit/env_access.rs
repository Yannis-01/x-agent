use super::*;
use std::time::Duration;

#[test]
fn extensions_and_timeouts_use_declared_fields() {
    for name in [
        EXTRA_BODY,
        EXTRA_METADATA,
        STREAM_IDLE,
        STREAM_TOTAL,
        API_TIMEOUT,
    ] {
        assert!(ENVIRONMENT.declared(name));
    }
    assert!(!ENVIRONMENT.declared("UNREGISTERED_MODEL_OPTION"));
    assert!(ENVIRONMENT.var_os("UNREGISTERED_MODEL_OPTION").is_none());
}

#[test]
fn dedicated_stream_timeouts_override_the_generic_attempt_limit() {
    let read = |name: &str| {
        Some(
            match name {
                STREAM_IDLE => " 150 ",
                STREAM_TOTAL => "290",
                API_TIMEOUT => "210",
                _ => unreachable!(),
            }
            .to_owned(),
        )
    };
    let ms = |n| Some(Duration::from_millis(n));
    assert_eq!(resolve_timeouts(true, read), (ms(150), ms(290)));
    assert_eq!(resolve_timeouts(false, read), (None, ms(210)));
    for invalid in [
        "",
        "0",
        "-3",
        "1s",
        "1.0",
        "4294967296",
        "18446744073709551616",
    ] {
        assert_eq!(
            resolve_timeouts(true, |key| if key == API_TIMEOUT {
                read(key)
            } else {
                Some(invalid.into())
            }),
            (None, ms(210))
        );
        assert_eq!(
            resolve_timeouts(true, |_| Some(invalid.into())),
            (None, None)
        );
    }
}
