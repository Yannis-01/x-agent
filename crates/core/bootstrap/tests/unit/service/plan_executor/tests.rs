//! 计划执行器的单元测试：声明顺序、Active 确认、失败回收与缺失动作。

use super::*;
use cordis_rs::FiberState;
use core_assembly::{Batch, PlanEntry};
use core_contracts::PluginId;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct FakeRuntime {
    mounted: Vec<String>,
    states: Vec<(String, Option<FiberState>)>,
    events: Arc<Mutex<Vec<String>>>,
}

impl FakeRuntime {
    fn new() -> Self {
        Self::default()
    }
}

impl SegmentRuntime for FakeRuntime {
    async fn settled_state(&self, id: &PluginId) -> io::Result<Option<FiberState>> {
        Ok(self
            .states
            .iter()
            .find(|(name, _)| name == id.as_str())
            .and_then(|(_, state)| *state))
    }

    async fn unmount(&mut self, id: &PluginId) -> io::Result<bool> {
        self.events
            .lock()
            .unwrap()
            .push(format!("unmount:{}", id.as_str()));
        let Some(index) = self.mounted.iter().position(|name| name == id.as_str()) else {
            return Ok(false);
        };
        self.mounted.remove(index);
        Ok(true)
    }
}

fn entry(id: &str) -> PlanEntry {
    PlanEntry::new(id, Batch::Domain)
}

fn record(runtime: &FakeRuntime, event: String) {
    runtime.events.lock().unwrap().push(event);
}

fn events(runtime: &FakeRuntime) -> Vec<String> {
    runtime.events.lock().unwrap().clone()
}

fn mount_action(id: &'static str) -> MountAction<FakeRuntime> {
    action(move |runtime| {
        Box::pin(async move {
            record(runtime, format!("mount:{id}"));
            runtime.mounted.push(id.to_owned());
            runtime
                .states
                .push((id.to_owned(), Some(FiberState::Active)));
            Ok(())
        })
    })
}

fn inactive_action(id: &'static str) -> MountAction<FakeRuntime> {
    action(move |runtime| {
        Box::pin(async move {
            record(runtime, format!("mount:{id}"));
            runtime.mounted.push(id.to_owned());
            runtime
                .states
                .push((id.to_owned(), Some(FiberState::Pending)));
            Ok(())
        })
    })
}

fn failing_action(id: &'static str) -> MountAction<FakeRuntime> {
    action(move |runtime| {
        Box::pin(async move {
            record(runtime, format!("mount-fail:{id}"));
            Err(io::Error::other("fixture mount failure"))
        })
    })
}

#[tokio::test]
async fn executes_entries_in_declaration_order() {
    let mut runtime = FakeRuntime::new();
    // 动作表故意按与声明相反的顺序登记：执行顺序只能来自声明。
    let mut actions = MountActions::new();
    actions.insert(PluginId::from("c"), mount_action("c"));
    actions.insert(PluginId::from("b"), mount_action("b"));
    actions.insert(PluginId::from("a"), mount_action("a"));

    execute(
        &mut runtime,
        &[entry("a"), entry("b"), entry("c")],
        &mut actions,
    )
    .await
    .unwrap();

    assert_eq!(events(&runtime), ["mount:a", "mount:b", "mount:c"]);
    assert_eq!(runtime.mounted, ["a", "b", "c"]);
}

#[tokio::test]
async fn retires_mounted_entries_in_reverse_when_an_action_fails() {
    let mut runtime = FakeRuntime::new();
    let mut actions = MountActions::new();
    actions.insert(PluginId::from("a"), mount_action("a"));
    actions.insert(PluginId::from("b"), mount_action("b"));
    actions.insert(PluginId::from("c"), failing_action("c"));

    let error = execute(
        &mut runtime,
        &[entry("a"), entry("b"), entry("c")],
        &mut actions,
    )
    .await
    .expect_err("a failing action must abort the segment");

    assert_eq!(error.to_string(), "fixture mount failure");
    assert_eq!(
        events(&runtime),
        [
            "mount:a",
            "mount:b",
            "mount-fail:c",
            "unmount:b",
            "unmount:a",
        ]
    );
    assert!(runtime.mounted.is_empty());
}

#[tokio::test]
async fn retires_entries_when_a_plugin_does_not_reach_active() {
    let mut runtime = FakeRuntime::new();
    let mut actions = MountActions::new();
    actions.insert(PluginId::from("a"), mount_action("a"));
    actions.insert(PluginId::from("b"), inactive_action("b"));

    let error = execute(&mut runtime, &[entry("a"), entry("b")], &mut actions)
        .await
        .expect_err("a plugin that is not Active must abort the segment");

    assert_eq!(
        error.to_string(),
        "planned plugin `b` did not become active: Some(Pending)"
    );
    assert_eq!(
        events(&runtime),
        ["mount:a", "mount:b", "unmount:b", "unmount:a"]
    );
    assert!(runtime.mounted.is_empty());
}

#[tokio::test]
async fn reports_a_missing_action_before_mounting_anything() {
    let mut runtime = FakeRuntime::new();
    let mut actions = MountActions::new();
    actions.insert(PluginId::from("a"), mount_action("a"));

    let error = execute(&mut runtime, &[entry("a"), entry("b")], &mut actions)
        .await
        .expect_err("a declared entry without an action must fail");

    assert_eq!(error.to_string(), "no mount action for planned plugin `b`");
    assert!(events(&runtime).is_empty());
    assert!(runtime.mounted.is_empty());
}

#[tokio::test]
async fn selected_factory_runs_once_and_discarded_default_never_runs() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn counted(calls: Arc<AtomicUsize>) -> MountAction<FakeRuntime> {
        action(move |runtime| {
            Box::pin(async move {
                calls.fetch_add(1, Ordering::Relaxed);
                mount_action("slot")(runtime).await
            })
        })
    }

    let mut runtime = FakeRuntime::new();
    let default_calls = Arc::new(AtomicUsize::new(0));
    let replacement_calls = Arc::new(AtomicUsize::new(0));
    let entries = [entry("slot")];
    let mut actions =
        MountActions::from([(PluginId::from("slot"), counted(default_calls.clone()))]);
    select_actions(&entries, &mut actions, |id| {
        assert_eq!(id.as_str(), "slot");
        Ok(Some(counted(replacement_calls.clone())))
    })
    .unwrap();
    execute(&mut runtime, &entries, &mut actions).await.unwrap();
    assert_eq!(default_calls.load(Ordering::Relaxed), 0);
    assert_eq!(replacement_calls.load(Ordering::Relaxed), 1);
}
