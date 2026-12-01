use sha2::{Digest, Sha256};
use std::{env, fs, path::Path, process::Command};
fn sources(path: &Path, files: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(path).expect("Cordis source directory") {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            sources(&path, files);
        } else if path.extension().is_some_and(|value| value == "rs") {
            files.push(path);
        }
    }
}
fn main() {
    let root = std::path::PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let mut files = vec![root.join("Cargo.toml"), root.join("build.rs")];
    sources(&root.join("src"), &mut files);
    files.sort();
    let mut hash = Sha256::new();
    for path in files {
        println!("cargo:rerun-if-changed={}", path.display());
        hash.update(
            fs::read_to_string(path)
                .expect("UTF-8 source")
                .replace("\r\n", "\n"),
        );
    }
    let rustc = Command::new(env::var_os("RUSTC").unwrap())
        .arg("-vV")
        .output()
        .expect("rustc version");
    assert!(rustc.status.success());
    hash.update(rustc.stdout);
    let mut features: Vec<_> = env::vars()
        .filter_map(|(key, _)| {
            key.strip_prefix("CARGO_FEATURE_")
                .map(|value| value.to_lowercase().replace('_', "-"))
        })
        .collect();
    features.sort();
    for name in [
        "TARGET",
        "PROFILE",
        "DEBUG",
        "OPT_LEVEL",
        "CARGO_ENCODED_RUSTFLAGS",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
        hash.update(name);
        hash.update(env::var(name).unwrap_or_default());
    }
    for feature in &features {
        hash.update(feature);
    }
    let digest: [u8; 32] = hash.finalize().into();
    let source = format!(
        "#[doc(hidden)] pub const __CORE_BUILD_ID: [u8; 32] = {digest:?};\n#[doc(hidden)] pub const __CORE_FEATURES: &[&str] = &{features:?};\n"
    );
    fs::write(
        std::path::PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("native_build.rs"),
        source,
    )
    .unwrap();
}
