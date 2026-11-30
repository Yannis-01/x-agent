use super::NativeImage;

#[test]
fn incompatible_library_is_rejected_before_its_invalid_rust_factory_is_called() {
    let directory = tempfile::tempdir().unwrap();
    let library = directory
        .path()
        .join(format!("wrong_header{}", std::env::consts::DLL_SUFFIX));
    let output = std::process::Command::new("rustc")
        .args([
            "--crate-name",
            "cordis_wrong_header",
            "--crate-type",
            "cdylib",
            "--edition=2024",
        ])
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/wrong_header.rs.txt"),
        )
        .arg("-o")
        .arg(&library)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let error = NativeImage::open(&library)
        .err()
        .expect("foreign build must fail before factory invocation");
    assert!(
        error.message.contains("different Rust/Core build"),
        "{error}"
    );
}
