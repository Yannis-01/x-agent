//! Actual native Rust plugins loaded and unloaded in a single host process.
use cordis_rs::{PluginRunContext, PreparedPlugin, Service, sdk::FunctionPlugin};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
pub struct Metrics {
    pub resources: AtomicUsize,
    pub retired: AtomicUsize,
    pub calls: AtomicUsize,
    #[cfg(test)]
    pub call_gate: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>>,
}
struct Resource(Arc<Metrics>);
impl Drop for Resource {
    fn drop(&mut self) {
        self.0.resources.fetch_sub(1, Ordering::SeqCst);
        self.0.retired.fetch_add(1, Ordering::SeqCst);
    }
}
pub struct Tool {
    pub version: u8,
    _resource: Resource,
}
impl Service for Tool {
    const NAME: &'static str = "hotplug.text";
}
impl Tool {
    pub async fn execute(&self, text: String, delay_ms: u64) -> String {
        #[cfg(test)]
        let gate = self._resource.0.call_gate.lock().unwrap().take();
        #[cfg(test)]
        if let Some(gate) = gate {
            gate.notified().await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        match self.version {
            1 => text.to_uppercase(),
            _ => text.chars().rev().collect(),
        }
    }
}
pub fn prepare(version: u8, metrics: Arc<Metrics>) -> PreparedPlugin<FunctionPlugin<()>> {
    PreparedPlugin::prepare(
        FunctionPlugin::new(
            format!("text-v{version}"),
            move |scope: PluginRunContext, _: Arc<()>| {
                let metrics = metrics.clone();
                async move {
                    if version == 3 {
                        return Err(std::io::Error::other(
                            "demonstration candidate initialization failure",
                        ));
                    }
                    metrics.resources.fetch_add(1, Ordering::SeqCst);
                    scope
                        .provide(Arc::new(Tool {
                            version,
                            _resource: Resource(metrics),
                        }))
                        .map_err(std::io::Error::other)?;
                    Ok(())
                }
            },
        ),
        (),
    )
    .expect("static demonstration plugin configuration")
}
