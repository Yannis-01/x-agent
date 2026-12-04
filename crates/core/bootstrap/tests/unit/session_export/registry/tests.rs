use super::*;
use crate::session_export::{SessionExportPlugin, SessionExportService};
use codeagent_plugin_session_management::storage::SqliteStore;
use context_management_contracts::{SessionExportReceipt, SessionExportSnapshot};
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{PreparedPlugin, Runtime};

struct WrongReceipt(SqliteStore);

impl SessionExportStore for WrongReceipt {
    fn begin_export(
        &self,
        query: SessionExportQuery<'_>,
        key_digest: &str,
    ) -> Result<[u8; 32], SessionExportError> {
        self.0.begin_export(query, key_digest)
    }

    fn read_export(
        &self,
        query: SessionExportQuery<'_>,
    ) -> Result<SessionExportSnapshot, SessionExportError> {
        self.0.read_export(query)
    }

    fn commit_export(
        &self,
        audit: SessionExportAudit<'_>,
    ) -> Result<SessionExportReceipt, SessionExportError> {
        let mut receipt = self.0.commit_export(audit)?;
        receipt.owner = "other-owner".into();
        Ok(receipt)
    }

    fn authorize_export(&self, session: &str, owner: &str) -> Result<(), SessionExportError> {
        self.0.authorize_export(session, owner)
    }
}

#[tokio::test]
async fn export_never_exposes_download_for_mismatched_or_retired_receipt_service() {
    let sqlite = SqliteStore::open_in_memory().unwrap();
    sqlite.create_legacy_local_session("s").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(SessionExportPlugin, Arc::new(WrongReceipt(sqlite))).unwrap(),
        )
        .await
        .unwrap();
    // SessionExports must observe the backend error after withdrawal, not a Cordis call error.
    let store = context
        .reflect()
        .get::<SessionExportService>(cordis_rs::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let exports = SessionExports::new(directory.path().to_path_buf());
    let request = |key: &str, confirmation_token| Request {
        request_id: "request".into(),
        idempotency_key: key.into(),
        state_version: 0,
        confirmation_token,
    };

    let preview = exports
        .apply(store.as_ref(), "s", "local-user", request("first", None))
        .unwrap();
    let token = preview["confirmation_token"].as_str().unwrap().to_owned();
    assert_eq!(
        exports.apply(
            store.as_ref(),
            "s",
            "local-user",
            request("first", Some(token))
        ),
        Err(SessionExportError::Unavailable)
    );
    assert!(
        exports
            .entries
            .lock()
            .unwrap()
            .values()
            .all(|entry| entry.publication.is_none())
    );

    fiber.dispose().await.unwrap();
    assert_eq!(
        exports.apply(store.as_ref(), "s", "local-user", request("second", None)),
        Err(SessionExportError::Unavailable)
    );
}
