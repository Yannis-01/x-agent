use super::*;
#[test]
fn artifact_selection_uses_the_exact_fingerprint_identity_in_a_shared_output_directory() {
    let directory = tempfile::tempdir().unwrap();
    for name in [
        "libcontract-aaaa.rlib",
        "libcontract-bbbb.rlib",
        "libcontract-cccc.rlib",
    ] {
        std::fs::write(directory.path().join(name), name).unwrap();
    }
    assert_eq!(
        crate_artifact(directory.path(), "contract", "bbbb")
            .unwrap()
            .file_name()
            .unwrap(),
        "libcontract-bbbb.rlib"
    );
    assert!(crate_artifact(directory.path(), "contract", "missing").is_none());
}
#[test]
fn changed_contracts_only_reject_builds_reusing_the_same_contract_version() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("contract");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("lib.rs"), "before").unwrap();
    let library = Library {
        name: "contract".into(),
        version: Some("1.0.0".into()),
        path: directory.path().join("libcontract-aaaa.rlib"),
        source: Some((source.clone(), source_hash(&source).unwrap())),
    };
    let catalog = ArtifactCatalog {
        root: directory.path().into(),
        libraries: Mutex::new([(("contract".into(), Some("1.0.0".into())), library)].into()),
        directories: Default::default(),
    };
    std::fs::write(source.join("lib.rs"), "after").unwrap();
    let lock = directory.path().join("Cargo.lock");
    let bindings = directory.path().join("bindings");
    std::fs::write(&lock, "[[package]]\nname='unrelated'\nversion='1.0.0'\n").unwrap();
    catalog.bindings(&lock, &bindings).unwrap();
    std::fs::write(&lock, "[[package]]\nname='contract'\nversion='2.0.0'\n").unwrap();
    catalog.bindings(&lock, &bindings).unwrap();
    std::fs::write(&lock, "[[package]]\nname='contract'\nversion='1.0.0'\n").unwrap();
    assert!(catalog.bindings(&lock, &bindings).is_err());
}

#[test]
fn a_new_shared_contract_version_can_be_registered_beside_the_previous_version() {
    let directory = tempfile::tempdir().unwrap();
    let catalog = ArtifactCatalog {
        root: directory.path().join("frozen"),
        libraries: Default::default(),
        directories: Default::default(),
    };
    std::fs::create_dir_all(&catalog.root).unwrap();
    for version in ["1.0.0", "2.0.0"] {
        let source = directory.path().join(version);
        std::fs::create_dir(&source).unwrap();
        let manifest = source.join("Cargo.toml");
        std::fs::write(
            &manifest,
            format!("[package]\nname='shared-contracts'\nversion='{version}'"),
        )
        .unwrap();
        let artifact = source.join(format!("libshared_contracts-{version}.rlib"));
        std::fs::write(&artifact, version).unwrap();
        let metadata = serde_json::json!({"packages":[{"id":version,"name":"shared-contracts","version":version,"manifest_path":manifest}]});
        let message = serde_json::json!({"reason":"compiler-artifact","package_id":version,"target":{"name":"shared_contracts"},"filenames":[artifact]}).to_string();
        catalog.add_contracts(&message, &metadata).unwrap();
    }
    assert_eq!(catalog.libraries.lock().unwrap().len(), 2);
}
