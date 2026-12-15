//! 诊断指标与归档格式的回归。

use codeagent_plugin_runtime_diagnostics::{archive, http_metrics::Metrics};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{io::Read, time::Duration};

#[derive(Serialize)]
struct Snapshot {
    value: u32,
}

#[test]
fn metrics_classify_http_status_and_accumulate_elapsed_time() {
    let metrics = Metrics::new();
    metrics.record(200, Duration::from_micros(10));
    metrics.record(404, Duration::from_micros(20));
    metrics.record(500, Duration::from_micros(30));
    let report = serde_json::to_value(metrics.snapshot()).unwrap();
    assert_eq!(report["http_completed"], 3);
    assert_eq!(report["http_client_errors"], 1);
    assert_eq!(report["http_server_errors"], 1);
    assert_eq!(report["http_elapsed_micros"], 60);
}

#[test]
fn archive_has_fixed_members_and_matching_manifest() {
    let bytes = archive::build(Snapshot { value: 7 }).unwrap();
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    assert_eq!(zip.len(), 2);

    let mut diagnostics = Vec::new();
    zip.by_name("diagnostics.json")
        .unwrap()
        .read_to_end(&mut diagnostics)
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&diagnostics).unwrap()["value"],
        7
    );

    let mut manifest = String::new();
    zip.by_name("manifest.json")
        .unwrap()
        .read_to_string(&mut manifest)
        .unwrap();
    let manifest: serde_json::Value = serde_json::from_str(&manifest).unwrap();
    assert_eq!(manifest["format_version"], 1);
    assert_eq!(manifest["files"][0]["name"], "diagnostics.json");
    assert_eq!(manifest["files"][0]["size_bytes"], diagnostics.len());
    assert_eq!(
        manifest["files"][0]["sha256"],
        hex::encode(Sha256::digest(&diagnostics))
    );
}
