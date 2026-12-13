use super::*;

#[test]
fn invalid_names_are_not_forwarded_to_the_process() {
    for name in ["", "a=b", "a\0b"] {
        assert_eq!(process(name), None);
    }
}

#[cfg(not(windows))]
#[test]
fn unsupported_platforms_do_not_emulate_persistence() {
    for scope in [crate::Scope::User, crate::Scope::System] {
        assert_eq!(
            read(scope, "EXAMPLE").unwrap_err().kind(),
            std::io::ErrorKind::Unsupported
        );
        assert_eq!(
            write(scope, "EXAMPLE", None).unwrap_err().kind(),
            std::io::ErrorKind::Unsupported
        );
    }
}
