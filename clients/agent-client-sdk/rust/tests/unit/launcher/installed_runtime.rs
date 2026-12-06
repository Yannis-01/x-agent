use super::{bundled_runtime_name, installed_runtime};
use std::{env::consts::EXE_SUFFIX, fs};

#[test]
fn finds_native_core_without_selecting_the_separate_launcher_in_an_old_bundle() {
    let install = tempfile::tempdir().unwrap();
    let dir = install.path();
    assert_eq!(installed_runtime(dir), None);
    let product = dir.join(format!("codeagent{EXE_SUFFIX}"));
    create_runtime(&product);
    assert_eq!(installed_runtime(dir).unwrap(), product);
    let bundled = dir.join(bundled_runtime_name());
    create_runtime(&bundled);
    assert_eq!(installed_runtime(dir).unwrap(), bundled);
    let legacy = dir.join(format!("codeagent-core{EXE_SUFFIX}"));
    create_runtime(&legacy);
    assert_eq!(installed_runtime(dir).unwrap(), legacy);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(installed_runtime(dir).unwrap(), bundled);
        fs::set_permissions(&bundled, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(installed_runtime(dir).unwrap(), product);
        fs::set_permissions(&product, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(installed_runtime(dir), None);
    }
}

fn create_runtime(path: &std::path::Path) {
    fs::write(path, b"runtime").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
}
