use codeagent_environment::{Environment, Field, Scope};
use std::{ffi::OsStr, io::ErrorKind};

#[test]
fn process_overlay_is_shared_only_with_registered_readers() {
    let env = Environment::isolated();
    let writer = env
        .register(
            "editor",
            &[Field::new("APP_MODE").writable(Scope::Temporary)],
        )
        .unwrap();
    let reader = env.reader("consumer");
    env.write("editor", Scope::Temporary, "APP_MODE", Some(OsStr::new("")))
        .unwrap();
    assert_eq!(reader.get_os("APP_MODE"), None);
    assert_eq!(
        env.write("consumer", Scope::Temporary, "APP_MODE", None)
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied
    );
    let first = env.register("consumer", &[Field::new("APP_MODE")]).unwrap();
    let second = env.register("consumer", &[Field::new("APP_MODE")]).unwrap();
    assert_eq!(reader.get_os("APP_MODE").as_deref(), Some(OsStr::new("")));
    drop(first);
    assert_eq!(
        env.write("editor", Scope::User, "APP_MODE", None)
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied
    );
    env.write(
        "editor",
        Scope::Temporary,
        "APP_MODE",
        Some(OsStr::new("demo-private")),
    )
    .unwrap();
    assert!(!format!("{:?}", env.catalog()).contains("demo-private"));
    assert_eq!(
        reader.get_os("APP_MODE").as_deref(),
        Some(OsStr::new("demo-private"))
    );
    drop(second);
    assert_eq!(reader.get_os("APP_MODE"), None);
    env.write("editor", Scope::Temporary, "APP_MODE", None)
        .unwrap();
    assert!(env.reader("editor").get_os("APP_MODE").is_none());
    drop(writer);
    assert!(env.catalog().is_empty());
}

#[test]
fn invalid_batches_leave_no_grants_and_invalid_writes_leave_existing_values() {
    let env = Environment::isolated();
    for bad in ["", "BAD=NAME", "ANY_*", "BAD\0KEY"] {
        assert!(
            env.register("test", &[Field::new("OK"), Field::new(bad)])
                .is_err()
        );
    }
    assert!(
        env.register("test", &[Field::new("COUNT").integer(1..=20, 21)])
            .is_err()
    );
    assert!(env.catalog().is_empty());
    let reader = env.reader("test");
    assert_eq!(reader.integer("COUNT"), None);
    let _lease = env
        .register(
            "test",
            &[Field::new("COUNT")
                .integer(1..=20, 3)
                .writable(Scope::Temporary)],
        )
        .unwrap();
    assert_eq!(reader.integer("COUNT"), Some(3));
    env.write("test", Scope::Temporary, "COUNT", Some(OsStr::new("12")))
        .unwrap();
    for bad in ["0", "21", "1\0", "X"] {
        assert_eq!(
            env.write("test", Scope::Temporary, "COUNT", Some(OsStr::new(bad)))
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput
        );
    }
    assert_eq!(reader.integer("COUNT"), Some(12));
    assert_eq!(reader.get_os("count").is_some(), cfg!(windows));
}

#[test]
fn inherited_value_is_restored_after_a_temporary_override() {
    let env = Environment::process();
    let _lease = env
        .register("test", &[Field::new("PATH").writable(Scope::Temporary)])
        .unwrap();
    let reader = env.reader("test");
    let inherited = std::env::var_os("PATH");
    assert_eq!(reader.get_os("PATH"), inherited);
    env.write(
        "test",
        Scope::Temporary,
        "PATH",
        Some(OsStr::new("isolated")),
    )
    .unwrap();
    assert_eq!(std::env::var_os("PATH"), inherited);
    assert_eq!(
        reader.get_os("PATH").as_deref(),
        Some(OsStr::new("isolated"))
    );
    env.write("test", Scope::Temporary, "PATH", None).unwrap();
    assert_eq!(reader.get_os("PATH"), inherited);
}
