//! 同一 Turn 的历史版本与停用快照只按完整装配身份选择。

use super::*;
use codeagent_plugin_model_providers::{LoopbackModelPlugin, LoopbackModelProvider};
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{FiberHandle, PreparedPlugin, Runtime};

async fn mounted_provider(tools: Vec<TextOperation>) -> (LoopbackModelService, FiberHandle) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let provider = LoopbackModelProvider::new("127.0.0.1:9000".parse().unwrap(), "fixture", None)
        .unwrap()
        .with_text_tools(tools);
    let fiber = context
        .spawn(PreparedPlugin::prepare(LoopbackModelPlugin, provider).unwrap())
        .await
        .unwrap();
    let service = context
        .reflect()
        .get::<LoopbackModelService>(cordis_rs::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    (service.as_ref().clone(), fiber)
}

fn saved(snapshot: &DispatchSnapshot) -> TurnProviderBinding {
    let identity = snapshot.provider.approval_provider_identity().unwrap();
    TurnProviderBinding {
        plugin_id: identity.plugin_id.to_string(),
        plugin_version: identity.plugin_version.to_string(),
        config_digest: hex::encode(identity.config_digest),
        model: None,
    }
}

#[tokio::test]
async fn provider_binding_distinguishes_old_new_disabled_and_static_runtime_changes() {
    let (base, fiber) = mounted_provider(vec![TextOperation::SaveArtifact]).await;
    let worker = |digest| Some((TextOperation::Uppercase, [digest; 32]));
    let snapshot = |tool, wasm, memory| DispatchSnapshot {
        provider: snapshot_provider(&base, tool, None, wasm, memory),
        worker: None,
        wasi_tools: WasiTextCatalog::default(),
        memory: None,
    };
    let old = snapshot(worker(1), Some([3; 32]), Some([4; 32]));
    let new = snapshot(worker(2), Some([3; 32]), Some([4; 32]));
    let disabled = snapshot(None, Some([3; 32]), Some([4; 32]));
    let original = saved(&old);
    assert!(!new.matches(&original));
    assert!(!disabled.matches(&original));
    assert!(old.matches(&original));
    assert!(!snapshot(worker(1), Some([5; 32]), Some([4; 32])).matches(&original));
    assert!(!snapshot(worker(1), Some([3; 32]), Some([5; 32])).matches(&original));
    assert!(snapshot(None, Some([3; 32]), Some([4; 32])).matches(&saved(&disabled)));
    assert!(
        snapshot(None, None, None)
            .provider
            .pins_dispatch_configuration()
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn restores_only_the_pinned_memory_version_or_original_disabled_state() {
    let (base, fiber) = mounted_provider(Vec::new()).await;
    let assemble = |memory: Option<u8>, wasi: WasiSnapshot| DispatchSnapshot {
        provider: snapshot_provider(
            &base,
            None,
            Some([0x51; 32]),
            wasi.tools.fingerprint(),
            memory.map(|version| [version; 32]),
        ),
        worker: None,
        wasi_tools: wasi.tools,
        memory: None,
    };
    let old = saved(&assemble(Some(1), WasiSnapshot::default()));
    let disabled = saved(&assemble(None, WasiSnapshot::default()));
    let candidates = || vec![WasiSnapshot::default()];
    let restored = select_pinned_snapshot([Some(2), Some(1)], candidates(), &old, assemble)
        .expect("上一份精确装配仍可用");
    assert!(restored.matches(&old));
    assert!(select_pinned_snapshot([Some(2), None], candidates(), &old, assemble).is_none());
    let restored = select_pinned_snapshot([Some(2), Some(1)], candidates(), &disabled, assemble)
        .expect("原来禁用排序的装配仍可恢复");
    assert!(restored.matches(&disabled));
    assert!(!restored.matches(&old));
    fiber.dispose().await.unwrap();
}
