//! 副作用账本插件的发布与代次退役行为。

use agent_runtime_contracts::{EffectLedger, EffectLedgerError};
use codeagent_plugin_session_management::storage::SqliteStore;
use codeagent_plugin_session_management::turn_storage::EffectLedgerPlugin;
use context_management_contracts::services::EffectLedgerService;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use std::sync::Arc;

#[tokio::test]
async fn publishes_the_ledger_and_refuses_new_work_after_retirement() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let backend: Arc<dyn EffectLedger> = Arc::new(SqliteStore::open_in_memory().unwrap());
    let prepared = PreparedPlugin::prepare(EffectLedgerPlugin, backend).unwrap();
    let fiber = context.spawn(prepared).await.unwrap();
    let ledger = context
        .get::<EffectLedgerService>()
        .unwrap()
        .trace(context.clone())
        .original()
        .clone();
    assert!(ledger.ensure_available().is_ok());

    fiber.dispose().await.unwrap();

    assert!(matches!(
        ledger.ensure_available(),
        Err(EffectLedgerError::Unavailable)
    ));
}
