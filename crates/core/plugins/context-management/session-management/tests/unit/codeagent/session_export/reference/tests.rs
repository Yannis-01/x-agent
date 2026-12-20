//! 引用可用性判定：会话媒体 URI、纯 sha256 摘要、远程地址、本机路径与块序号五类形态。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionMediaService;
use context_management_contracts::session::session_media::{MediaType, SessionMediaApi};
use sha2::{Digest, Sha256};

use super::{ManagedReferences, ReferenceProbe, ReferenceShape, is_sha256_hex, shape};
use crate::codeagent::session_export::{ExportReference, ReferenceAvailability};
use crate::codeagent::session_media::SessionMedia;

const SID: &str = "11111111-1111-4111-8111-111111111111";
const PROJECT: &str = "project";
const PAYLOAD: &[u8] = b"attachment payload";

fn sid() -> SessionId {
    SessionId::new(SID)
}

/// 会话媒体根：`{home}/projects/{project}/{session}`。
fn session_dir(home: &Path) -> PathBuf {
    let directory = home.join("projects").join(PROJECT).join(SID);
    fs::create_dir_all(&directory).expect("session directory");
    directory
}

fn digest_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 已写入一份媒体的会话：媒体 URI、绝对路径与判定器。
struct Fixture {
    probe: ManagedReferences,
    uri: String,
    absolute: PathBuf,
}

impl Fixture {
    async fn open(home: &Path) -> Self {
        session_dir(home);
        let media = SessionMedia::new(home).expect("media store");
        let path = media
            .to_media(&sid(), MediaType::Plain, Some("attachment"), PAYLOAD)
            .await
            .expect("media write");
        let uri = path.0.clone();
        let absolute = media
            .get_media_absolute_path(&sid(), &uri)
            .await
            .expect("media path");
        let probe = ManagedReferences::new(Arc::new(SessionMediaService {
            api: Box::new(media),
        }));
        Self {
            probe,
            uri,
            absolute,
        }
    }

    async fn availability(&self, reference_id: &str) -> ReferenceAvailability {
        let reference = ExportReference {
            kind: "attachment".to_owned(),
            reference_id: reference_id.to_owned(),
            display_label: "report.bin".to_owned(),
            availability: ReferenceAvailability::Unverified,
        };
        self.probe.availability(&sid(), &reference).await
    }
}

#[tokio::test]
async fn media_uri_is_present_while_bytes_exist() {
    let home = tempfile::tempdir().expect("temp dir");
    let fixture = Fixture::open(home.path()).await;

    assert_eq!(
        fixture.availability(&fixture.uri).await,
        ReferenceAvailability::Present
    );
    // 省略协议头的 `//<sid>/<type>/<id>` 同样按完整媒体 URI 判定。
    let bare = fixture.uri.trim_start_matches("session-media:");
    assert_eq!(
        fixture.availability(bare).await,
        ReferenceAvailability::Present
    );
}

#[tokio::test]
async fn media_uri_is_missing_after_bytes_removed() {
    let home = tempfile::tempdir().expect("temp dir");
    let fixture = Fixture::open(home.path()).await;
    fs::remove_file(&fixture.absolute).expect("remove media");

    assert_eq!(
        fixture.availability(&fixture.uri).await,
        ReferenceAvailability::Missing
    );
}

#[tokio::test]
async fn digest_is_present_while_bytes_exist() {
    let home = tempfile::tempdir().expect("temp dir");
    let fixture = Fixture::open(home.path()).await;
    let digest = digest_hex(PAYLOAD);

    assert!(is_sha256_hex(&digest));
    assert_eq!(
        fixture.availability(&digest).await,
        ReferenceAvailability::Present
    );
}

#[tokio::test]
async fn digest_is_missing_after_bytes_removed() {
    let home = tempfile::tempdir().expect("temp dir");
    let fixture = Fixture::open(home.path()).await;
    let digest = digest_hex(PAYLOAD);
    fs::remove_file(&fixture.absolute).expect("remove media");

    assert_eq!(
        fixture.availability(&digest).await,
        ReferenceAvailability::Missing
    );
}

#[tokio::test]
async fn unknown_digest_is_missing() {
    let home = tempfile::tempdir().expect("temp dir");
    let fixture = Fixture::open(home.path()).await;
    let unknown = digest_hex(b"never stored");

    assert_eq!(
        fixture.availability(&unknown).await,
        ReferenceAvailability::Missing
    );
}

#[tokio::test]
async fn remote_url_stays_unverified() {
    let home = tempfile::tempdir().expect("temp dir");
    let fixture = Fixture::open(home.path()).await;

    for reference_id in [
        "https://example.invalid/report.bin",
        "http://example.invalid/report.bin",
    ] {
        assert_eq!(
            fixture.availability(reference_id).await,
            ReferenceAvailability::Unverified,
            "{reference_id}"
        );
    }
}

#[tokio::test]
async fn local_path_stays_unverified() {
    let home = tempfile::tempdir().expect("temp dir");
    let fixture = Fixture::open(home.path()).await;

    for reference_id in ["C:\\work\\report.bin", "/tmp/report.bin", "file:///tmp/x"] {
        assert_eq!(
            fixture.availability(reference_id).await,
            ReferenceAvailability::Unverified,
            "{reference_id}"
        );
    }
}

#[tokio::test]
async fn block_index_stays_unverified() {
    let home = tempfile::tempdir().expect("temp dir");
    let fixture = Fixture::open(home.path()).await;

    assert_eq!(
        fixture.availability("#image").await,
        ReferenceAvailability::Unverified
    );
}

#[test]
fn shape_routes_each_reference_form() {
    assert_eq!(shape("https://a/b"), ReferenceShape::Remote);
    assert_eq!(shape("session-media://s/plain/x"), ReferenceShape::Media);
    assert_eq!(shape("//s/plain/x"), ReferenceShape::Media);
    assert_eq!(shape(&digest_hex(PAYLOAD)), ReferenceShape::Digest);
    assert_eq!(shape("C:\\work\\report.bin"), ReferenceShape::LocalOrOpaque);
    assert_eq!(shape("#image"), ReferenceShape::LocalOrOpaque);
    assert_eq!(shape(""), ReferenceShape::LocalOrOpaque);
}
