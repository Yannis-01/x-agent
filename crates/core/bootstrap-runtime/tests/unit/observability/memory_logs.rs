//! Memory diagnostics share the Core file and must not leak to CLI stderr.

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
fn memory_plugin_events_route_once_to_the_core_log_but_not_to_stderr() {
    let local = Captured::default();
    let stderr = Captured::default();
    let local_writer = local.clone();
    let stderr_writer = stderr.clone();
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
            Some(move || stderr_writer.clone()),
            tracing_subscriber::filter::LevelFilter::TRACE,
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

    let lines = local.lines();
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
    assert!(stderr.lines().is_empty());
}
