use super::*;
use crate::plugin::BuiltinRuntime;
use cordis_plugin_sdk::sdk::FunctionPlugin;
use std::sync::atomic::{AtomicUsize, Ordering};

fn group() -> ConfigNode {
    ConfigNode::Group {
        id: "group".into(),
        disabled: false,
        children: Vec::new(),
    }
}

fn replay_node(id: &str) -> ConfigNode {
    ConfigNode::Plugin {
        id: id.into(),
        module: "core.builtin/target".into(),
        config: serde_json::Value::Null,
        disabled: false,
    }
}

fn failing_plugin(calls: Arc<AtomicUsize>) -> PreparedPlugin<FunctionPlugin<()>> {
    let plugin = FunctionPlugin::new("target", move |_, _: Arc<()>| {
        let call = calls.fetch_add(1, Ordering::Relaxed);
        async move { Err::<(), _>(io::Error::other(format!("activation {call}"))) }
    });
    PreparedPlugin::prepare(plugin, ()).unwrap()
}

fn assert_tree_conflict(error: io::Error) {
    let detail = error
        .get_ref()
        .unwrap()
        .downcast_ref::<BuiltinLoadError>()
        .unwrap();
    assert!(matches!(
        detail,
        BuiltinLoadError::Tree(ConfigTreeError::Conflict(_))
    ));
    assert_eq!(detail.code(), "cordis.load");
    let cause = detail.source().unwrap();
    assert!(cause.is::<ConfigTreeError>());
    assert!(!format!("{error} {error:?}").contains(&cause.to_string()));
}

#[test]
fn preparation_keeps_private_causes_out_of_display_and_debug() {
    for message in ["internal-config-value", "内部配置值"] {
        let cause = io::Error::other(message);
        let error = io::Error::other(BuiltinLoadError::Preparation(Box::new(cause)));
        let detail = error
            .get_ref()
            .unwrap()
            .downcast_ref::<BuiltinLoadError>()
            .unwrap();
        assert_eq!(detail.code(), "cordis.prepare");
        assert_eq!(detail.source().unwrap().to_string(), message);
        assert!(error.to_string().contains(detail.code()));
        assert!(!format!("{error} {error:?}").contains(message));
    }
}

#[tokio::test]
async fn reinstall_classifies_a_conflict_removing_the_disposed_entry() {
    let mut runtime = BuiltinRuntime::new();
    let host = runtime.plugin_host().await.unwrap();
    let tree = &host.inner.tree;
    let plugin = FunctionPlugin::new("target", |_: PluginRunContext, _: Arc<()>| async {
        Ok::<_, Infallible>(())
    });
    let prepared = PreparedPlugin::prepare(plugin, ()).unwrap();
    let old = host.install("target", prepared.clone()).await.unwrap();
    old.dispose().await.unwrap();

    // Queue both edits before the current-thread executor runs the tree worker.
    let (edit, reinstall) = tokio::join!(
        biased;
        tree.create(tree.snapshot().revision, None, 0, group()),
        host.install_locked("target", prepared.clone()),
    );
    edit.unwrap();
    assert_tree_conflict(reinstall.unwrap_err());
    assert_eq!(host.fiber("target").unwrap().id(), old.id());
    host.install("target", prepared).await.unwrap();
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn concurrent_module_replay_cannot_supply_the_cause_of_a_create_conflict() {
    for replay_id in ["alias", "target"] {
        let mut runtime = BuiltinRuntime::new();
        let host = runtime.plugin_host().await.unwrap();
        let tree = &host.inner.tree;
        let calls = Arc::new(AtomicUsize::new(0));
        let revision = tree.snapshot().revision;
        // The replay uses the revision committed by the group edit. The host's
        // create is queued last with the original revision and never activates.
        let (edit, replay, install) = tokio::join!(
            biased;
            tree.create(revision, None, 0, group()),
            tree.create(revision + 1, None, 1, replay_node(replay_id)),
            host.install_locked("target", failing_plugin(calls.clone())),
        );
        edit.unwrap();
        assert!(replay.is_err());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_tree_conflict(install.unwrap_err());
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn failed_edits_of_the_same_entry_keep_their_own_activation_causes() {
    let mut runtime = BuiltinRuntime::new();
    let host = runtime.plugin_host().await.unwrap();
    let tree = &host.inner.tree;
    let calls = Arc::new(AtomicUsize::new(0));
    let (replay, install) = tokio::join!(
        biased;
        tree.create(tree.snapshot().revision, None, 0, replay_node("target")),
        host.install_locked("target", failing_plugin(calls.clone())),
    );
    assert!(replay.is_err());
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    let error = install.unwrap_err();
    let detail = error
        .get_ref()
        .unwrap()
        .downcast_ref::<BuiltinLoadError>()
        .unwrap();
    assert_eq!(detail.code(), "cordis.activate");
    let cause = detail.source().unwrap().source().unwrap();
    assert_eq!(
        cause.downcast_ref::<io::Error>().unwrap().to_string(),
        "activation 1"
    );
    runtime.shutdown().await.unwrap();
}
