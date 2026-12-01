//! 发行认证命令。待签载荷可交给离线签名器，进程无需读取任何私钥。

use super::{HELP, Result, bounded_read, public_key_bytes, publish, trust, verify_zip_package};
use codeagent_plugin_extension_management::{
    CertificationReceipt, CertificationRisk, CertificationStatus, CertificationSubject,
    HostCompatibility,
};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_PACKAGE: u64 = 128 * 1024 * 1024;
const MAX_LOCK: u64 = 8 * 1024 * 1024;
const MAX_REPORT: u64 = 1024 * 1024;

pub(super) fn run(arguments: &[&str]) -> Result<()> {
    match arguments {
        ["certification-subject", inputs @ ..] if inputs.len() == 6 => {
            println!("{}", serde_json::to_string(&subject(inputs)?)?);
        }
        [
            "certification-draft",
            inputs @ ..,
            report,
            authority,
            expiry,
            output,
        ] if inputs.len() == 6 => {
            let receipt = CertificationReceipt::issue_draft(
                subject(inputs)?,
                authority,
                &read(report, MAX_REPORT)?,
                now()?,
                expiry.parse()?,
            )?;
            publish(Path::new(output), &serde_json::to_vec_pretty(&receipt)?)?;
        }
        ["certification-message", receipt, output] => {
            publish(
                Path::new(output),
                &read_receipt(receipt)?.signing_message()?,
            )?;
        }
        [
            "certification-verify",
            inputs @ ..,
            report,
            receipt,
            signature,
            authority,
            key,
        ] if inputs.len() == 6 => {
            let receipt = read_receipt(receipt)?;
            let key = public_key_bytes(key)?;
            // 发布签名证明制品来源，评审签名证明测试结果，两把公钥独立配置。
            if receipt.authority_key_id != *authority || key == public_key_bytes(inputs[2])? {
                return Err("independent certification authority is required".into());
            }
            let report = read(report, MAX_REPORT)?;
            let status = receipt.verify(
                &read(signature, 64)?,
                &trust(authority, key)?,
                &report,
                &subject(inputs)?,
                now()?,
            )?;
            println!("{}", serde_json::to_string(&status)?);
            if status != CertificationStatus::Certified {
                return Err("plugin release requires new certification".into());
            }
        }
        _ => return Err(HELP.into()),
    }
    Ok(())
}

fn read(path: &str, maximum: u64) -> Result<Vec<u8>> {
    Ok(bounded_read(Path::new(path), maximum)?)
}

fn read_receipt(path: &str) -> Result<CertificationReceipt> {
    Ok(serde_json::from_slice(&read(path, MAX_REPORT)?)?)
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn subject(inputs: &[&str]) -> Result<CertificationSubject> {
    let [
        archive,
        publisher_id,
        publisher_key,
        dependency_lock,
        runtime_lock,
        risk,
    ] = inputs
    else {
        return Err(HELP.into());
    };
    let risk: CertificationRisk = match *risk {
        "low" => CertificationRisk::Low,
        "medium" => CertificationRisk::Medium,
        "high" => CertificationRisk::High,
        "critical" => CertificationRisk::Critical,
        _ => return Err("unknown certification risk".into()),
    };
    let package = verify_zip_package(
        &read(archive, MAX_PACKAGE)?,
        &trust(publisher_id, public_key_bytes(publisher_key)?)?,
    )?;
    let dependency_lock = read(dependency_lock, MAX_LOCK)?;
    let runtime_lock = read(runtime_lock, MAX_LOCK)?;
    Ok(CertificationSubject::from_verified_package(
        &package,
        &HostCompatibility::default(),
        &dependency_lock,
        &runtime_lock,
        risk,
    )?)
}
