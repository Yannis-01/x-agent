use codeagent_plugin_extension_management::PluginManifestExt as _;
use codeagent_plugin_extension_management::{
    CapabilityDecl, HostCompatibility, PluginManifest, TrustedKeyRing, verify_zip_package,
    zip_signing_payload,
};
use codeagent_plugin_sandbox_isolation::wasm_host::{WasiProfile, WasmHost, WasmLimits};
use core_contracts::CancellationToken;
use ed25519_dalek::{Signer, SigningKey};
use external_wire::worker::{InvokeRequest, InvokeResponse};
use prost::Message;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Write},
    time::{Duration, Instant},
};
use zip::{ZipWriter, write::SimpleFileOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let module = fs::read(
        args.next()
            .ok_or("expected path to the guest core module")?,
    )?;
    let component = wit_component::ComponentEncoder::default()
        .module(&module)?
        .validate(true)
        .encode()?;
    let argument = args.next();
    let text = argument
        .clone()
        .unwrap_or_else(|| "Hello, \u{4e16}\u{754c}! Stra\u{df}e".into());
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let digest = hex::encode(Sha256::digest(&component));
    let manifest_text = include_str!("manifest.yaml.in")
        .replace("@PLATFORM@", &platform)
        .replace("@SHA256@", &digest);
    if argument.as_deref() == Some("--draft") {
        let directory =
            std::path::PathBuf::from(args.next().ok_or("expected a new draft directory")?);
        let key_id = args.next().ok_or("expected your publisher key ID")?;
        if key_id.is_empty()
            || !key_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            return Err(
                "key ID must contain only ASCII letters, digits, dot, underscore or hyphen".into(),
            );
        }
        let manifest_text =
            manifest_text.replace("key_id: tutorial-local-only", &format!("key_id: {key_id}"));
        PluginManifest::from_yaml(&manifest_text)?;
        fs::create_dir(&directory)?;
        fs::write(directory.join("plugin.wasm"), &component)?;
        fs::write(directory.join("manifest.yaml"), manifest_text)?;
        println!("Created unsigned draft: {}", directory.display());
        return Ok(());
    }
    let manifest = PluginManifest::from_yaml(&manifest_text)?;
    let checksums = serde_json::to_vec(&serde_json::json!({"plugin.wasm": digest}))?;

    // Public demo seed. This trust ring exists only in this process.
    let key = SigningKey::from_bytes(&[0x75; 32]);
    let signature = key
        .sign(&zip_signing_payload(&manifest, &checksums)?)
        .to_bytes();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in [
        ("manifest.yaml", manifest_text.as_bytes()),
        ("checksums.json", checksums.as_slice()),
        ("signature.sig", signature.as_slice()),
        ("plugin.wasm", component.as_slice()),
    ] {
        zip.start_file(name, SimpleFileOptions::default())?;
        zip.write_all(data)?;
    }
    let mut trust = TrustedKeyRing::default();
    trust.insert("tutorial-local-only", key.verifying_key().to_bytes())?;
    let package = verify_zip_package(&zip.finish()?.into_inner(), &trust)?;
    let host = WasmHost::new(WasmLimits::default())?;
    let plugin = host.load_verified_component(
        &package,
        &HostCompatibility::default(),
        &CapabilityDecl {
            capability_type: "tool".into(),
            name: "uppercase".into(),
            service_version: 1,
        },
        WasiProfile::EmptyEnvironment,
    )?;

    let invoke =
        |capability: &str, input: &[u8]| -> Result<InvokeResponse, Box<dyn std::error::Error>> {
            let request = InvokeRequest {
                request_id: "tutorial-call-1".into(),
                capability: capability.into(),
                input: input.to_vec(),
                ..Default::default()
            };
            let output = plugin.invoke(
                &request.encode_to_vec(),
                Instant::now() + Duration::from_secs(3),
                &CancellationToken::new(),
            )?;
            let response = InvokeResponse::decode(output.as_slice())?;
            assert_eq!(response.request_id, request.request_id);
            assert_eq!(response.side_effect_state, "None");
            Ok(response)
        };
    let response = invoke("uppercase", text.as_bytes())?;
    assert_eq!(response.status, "completed");
    assert!(response.error.is_none());
    let output = String::from_utf8(response.output)?;
    assert_eq!(output, text.to_uppercase());
    println!("{output}");

    assert_eq!(invoke("count_characters", b"hello")?.status, "failed");
    assert_eq!(invoke("uppercase", &[0xff])?.status, "failed");
    Ok(())
}
