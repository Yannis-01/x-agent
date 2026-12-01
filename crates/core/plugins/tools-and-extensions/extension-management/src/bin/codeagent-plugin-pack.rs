//! 本地签名插件制品工具。

use codeagent_plugin_extension_management::{TrustedKeyRing, verify_zip_package};
use draft::PluginDraft;
use std::{
    env,
    error::Error,
    fs,
    io::{self, Read, Write},
    path::Path,
    process::ExitCode,
};

#[path = "codeagent-plugin-pack/certify.rs"]
mod certify;
#[path = "codeagent-plugin-pack/draft.rs"]
mod draft;
#[cfg(test)]
#[path = "../../tests/unit/bin/codeagent-plugin-pack/tests.rs"]
mod tests;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const HELP: &str = "codeagent-plugin-pack prepare <input-directory> <message-file>
codeagent-plugin-pack assemble <input-directory> <signature-file> <public-key-hex> <output.zip>
codeagent-plugin-pack verify <package.zip> <key-id> <public-key-hex>
codeagent-plugin-pack certification-subject <inputs>
codeagent-plugin-pack certification-draft <inputs> <report.json> <authority-key-id> <expiry-unix-seconds> <receipt.json>
codeagent-plugin-pack certification-message <receipt.json> <message-file>
codeagent-plugin-pack certification-verify <inputs> <report.json> <receipt.json> <receipt.sig> <authority-key-id> <authority-public-key-hex>
<inputs> = <package.zip> <publisher-key-id> <publisher-public-key-hex> <dependency-lock> <runtime-lock> <risk>";

fn main() -> ExitCode {
    let arguments: Vec<_> = env::args().skip(1).collect();
    match run(&arguments.iter().map(String::as_str).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", error.to_string().escape_debug());
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: &[&str]) -> Result<()> {
    match arguments {
        [] | ["--help" | "-h"] => println!("{HELP}"),
        ["prepare", root, output] => {
            let draft = PluginDraft::read(Path::new(root))?;
            publish(Path::new(output), &draft.signing_message()?)?;
        }
        ["assemble", root, signature, public_key, output] => {
            let draft = PluginDraft::read(Path::new(root))?;
            let signature = bounded_read(Path::new(signature), 64)?;
            let bytes = draft.assemble(&signature, public_key_bytes(public_key)?)?;
            publish(Path::new(output), &bytes)?;
        }
        ["verify", archive, key_id, public_key] => {
            let bytes = bounded_read(Path::new(archive), 128 * 1024 * 1024)?;
            let package =
                verify_zip_package(&bytes, &trust(key_id, public_key_bytes(public_key)?)?)?;
            println!(
                "{}",
                serde_json::json!({
                    "plugin_id": package.plugin().manifest.plugin_id,
                    "plugin_version": package.plugin().manifest.plugin_version,
                    "package_sha256": package.package_sha256(),
                })
            );
        }
        [
            "certification-subject"
            | "certification-draft"
            | "certification-message"
            | "certification-verify",
            ..,
        ] => {
            certify::run(arguments)?;
        }
        _ => return Err(HELP.into()),
    }
    Ok(())
}

fn public_key_bytes(raw: &str) -> Result<[u8; 32]> {
    let mut key = [0; 32];
    hex::decode_to_slice(raw, &mut key)?;
    Ok(key)
}

fn trust(id: &str, public_key: [u8; 32]) -> Result<TrustedKeyRing> {
    let mut trust = TrustedKeyRing::default();
    trust.insert(id.to_owned(), public_key)?;
    Ok(trust)
}

fn bounded_read(path: &Path, budget: u64) -> io::Result<Vec<u8>> {
    let file = fs::File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > budget {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid input file or size",
        ));
    }
    let mut bytes = Vec::new();
    file.take(budget + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > budget {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "input file exceeded byte budget",
        ));
    }
    Ok(bytes)
}

fn publish(path: &Path, content: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(content)?;
    file.as_file().sync_all()?;
    // 校验结束后才发布，已有同名制品必须由发布人显式清理。
    file.persist_noclobber(path)?;
    Ok(())
}
