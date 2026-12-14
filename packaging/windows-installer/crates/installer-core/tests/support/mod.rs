#![allow(dead_code)]

use installer_core::plugins::win_restricted_sandbox::{ServiceCommand, WinRestrictedSandboxPlugin};
use installer_plugin_api::InstallerError;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// The sandbox service commands one test asked for.
#[derive(Default)]
pub struct ServiceCommands {
    calls: Mutex<Vec<(PathBuf, Vec<String>)>>,
    /// Whether every command fails, as `wrsb.exe` does when it refuses.
    pub fail: std::sync::atomic::AtomicBool,
}

impl ServiceCommands {
    /// The arguments of every command, in order.
    pub fn args(&self) -> Vec<Vec<String>> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, args)| args.clone())
            .collect()
    }

    /// The program path every command was given.
    pub fn programs(&self) -> Vec<PathBuf> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(program, _)| program.clone())
            .collect()
    }

    /// A recorder whose commands all succeed.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            fail: Default::default(),
        })
    }

    /// The plugin that reports its commands to this recorder.
    pub fn plugin(self: &Arc<Self>) -> WinRestrictedSandboxPlugin {
        let recorder = Arc::clone(self);
        let run: Arc<ServiceCommand> = Arc::new(move |program, args| {
            recorder.calls.lock().unwrap().push((
                program.to_path_buf(),
                args.iter().map(|arg| arg.to_string()).collect(),
            ));
            if recorder.fail.load(std::sync::atomic::Ordering::Acquire) {
                Err(InstallerError::IntegrationFailed(
                    "the folder is writable by standard users".to_string(),
                ))
            } else {
                Ok(())
            }
        });
        WinRestrictedSandboxPlugin::with_service_command(run)
    }
}
