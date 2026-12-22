//! Memory plugin diagnostics route to the context-management log file.

use std::{
    io,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn lines(&self) -> Vec<serde_json::Value> {
        let bytes = self.0.lock().unwrap();
        std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

#[test]
fn memory_plugin_events_route_only_to_the_context_management_log() {
    let local = Captured::default();
    let runtime_log = Captured::default();
    let context_management = Captured::default();
    let subagent_log = Captured::default();
    let local_writer = local.clone();
    let runtime_writer = runtime_log.clone();
    let context_writer = context_management.clone();
    let subagent_writer = subagent_log.clone();
    let targets = [
        "codeagent_memory_auto_workspace",
        "codeagent_memory_dream",
        "codeagent_memory_experience",
        "codeagent_memory_eliminate",
    ];
    tracing::subscriber::with_default(
        super::subscriber(
            None,
            move || local_writer.clone(),
            move || runtime_writer.clone(),
            move || context_writer.clone(),
            std::io::sink,
            std::io::sink,
            move || subagent_writer.clone(),
        ),
        || {
            tracing::info!(
                target: "codeagent_memory_auto_workspace",
                memory_type = "auto",
                "fixture memory event"
            );
            tracing::info!(
                target: "codeagent_memory_dream",
                memory_type = "auto",
                "fixture memory event"
            );
            tracing::info!(
                target: "codeagent_memory_experience",
                memory_type = "auto",
                "fixture memory event"
            );
            tracing::info!(
                target: "codeagent_memory_eliminate",
                memory_type = "auto",
                "fixture memory event"
            );
        },
    );

    let lines = context_management.lines();
    let routed: Vec<&str> = lines
        .iter()
        .map(|line| line["target"].as_str().unwrap())
        .collect();
    assert_eq!(routed, targets);
    assert!(
        lines
            .iter()
            .all(|line| line["fields"]["message"] == "fixture memory event")
    );
    assert!(local.lines().is_empty());
    assert!(runtime_log.lines().is_empty());
    assert!(subagent_log.lines().is_empty());
}
