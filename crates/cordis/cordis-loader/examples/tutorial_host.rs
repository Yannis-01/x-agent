//! Small interactive host for the Tutorial's source-editing exercise.
use cordis_loader::{LoaderConfig, LoaderPlugin, PluginLoader};
use cordis_rs::{FiberState, PreparedPlugin, Runtime};
use std::{io, path::PathBuf};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let directory =
        PathBuf::from(std::env::args_os().nth(1).ok_or_else(|| {
            io::Error::other("usage: tutorial_host <trusted development directory>")
        })?);
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let owner = root
        .spawn(PreparedPlugin::prepare(
            LoaderPlugin,
            LoaderConfig::new(directory),
        )?)
        .await?;
    let snapshot = owner.ready().await?;
    assert_eq!(snapshot.state, FiberState::Active, "{:?}", snapshot.failure);
    let loader = root.lookup_service::<PluginLoader>()?;
    let mut watcher = loader.watch_directory()?;
    println!(
        "tutorial host pid={}; press Enter to stop",
        std::process::id()
    );

    let (stop, mut stopped) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = io::stdin().read_line(&mut String::new());
        let _ = stop.send(());
    });
    let mut last_error = None;
    loop {
        tokio::select! {
            _ = &mut stopped => break,
            changed = watcher.changed() => {
                let status = changed?;
                if status.error != last_error {
                    if let Some(error) = &status.error {
                        eprintln!("loader: {error}");
                    }
                    last_error = status.error;
                }
            }
        }
    }
    watcher.stop();
    watcher.stopped().await;
    drop(loader);
    let report = owner.dispose().await?;
    assert!(
        report.cleanup_failures.is_empty(),
        "{:?}",
        report.cleanup_failures
    );
    println!("tutorial host stopped");
    Ok(())
}
