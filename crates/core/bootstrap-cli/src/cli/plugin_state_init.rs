//! 将本机指定的 JSON 文件离线导入已签名 Worker 的初始状态。

use super::plugin_trust;
use core_bootstrap_runtime::{WorkerBinding, initialize_local_worker_state};
use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
};

const USAGE: &str = "codeagent plugin-state-init --data-dir <path> --worker <plugin@version#sha256> --state <state.json>";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut data_dir = None;
    let mut worker = None;
    let mut state_file = None;
    while let Some(flag) = args.next() {
        let target = match flag.to_str() {
            Some("-h" | "--help") => return writeln!(io::stdout().lock(), "{USAGE}"),
            Some("--data-dir") => &mut data_dir,
            Some("--worker") => &mut worker,
            Some("--state") => &mut state_file,
            _ => return Err(invalid_options()),
        };
        let value = args
            .next()
            .filter(|value| !value.is_empty())
            .ok_or_else(invalid_options)?;
        if target.replace(value).is_some() {
            return Err(invalid_options());
        }
    }
    let (Some(data_dir), Some(worker), Some(state_file)) = (data_dir, worker, state_file) else {
        return Err(invalid_options());
    };
    let binding = WorkerBinding::parse(worker.to_str().ok_or_else(invalid_options)?)?;
    initialize_local_worker_state(
        &PathBuf::from(data_dir),
        &binding,
        &PathBuf::from(state_file),
        plugin_trust::build_keys()?,
    )?;
    writeln!(
        io::stdout().lock(),
        "Initial state verified and stored for {}",
        binding.plugin_id()
    )
}

fn invalid_options() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, USAGE)
}
