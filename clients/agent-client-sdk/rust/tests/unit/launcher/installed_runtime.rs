use super::{bundled_runtime_name, installed_runtime};
use std::{env::consts::EXE_SUFFIX, fs};

#[test]
fn finds_native_core_without_selecting_the_separate_launcher_in_an_old_bundle() {
    let install = tempfile::tempdir().unwrap();
    let dir = install.path();
    assert_eq!(installed_runtime(dir), None);
    let product = dir.join(format!("codeagent{EXE_SUFFIX}"));
    fs::write(&product, b"native product").unwrap();
    assert_eq!(installed_runtime(dir).unwrap(), product);
    let bundled = dir.join(bundled_runtime_name());
    fs::write(&bundled, b"old SDK runtime").unwrap();
    assert_eq!(installed_runtime(dir).unwrap(), bundled);
    let legacy = dir.join(format!("codeagent-core{EXE_SUFFIX}"));
    fs::write(&legacy, b"old core").unwrap();
    assert_eq!(installed_runtime(dir).unwrap(), legacy);
}
