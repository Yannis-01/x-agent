//! 解析本机离线回放复验命令及固定输出。

use core_bootstrap_runtime::confirm_local_session_recovery;
use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
};

pub(super) const USAGE: &str = "codeagent confirm-session-recovery --data-dir <path> --session-id <id> --expected-revision <revision>";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let (mut data_dir, mut session_id, mut expected_revision) = (None, None, None);
    while let Some(flag) = args.next() {
        let target = match flag.to_str() {
            Some("-h" | "--help") => return writeln!(io::stdout().lock(), "{USAGE}"),
            Some("--data-dir") => &mut data_dir,
            Some("--session-id") => &mut session_id,
            Some("--expected-revision") => &mut expected_revision,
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
    let (Some(data_dir), Some(id), Some(revision)) = (data_dir, session_id, expected_revision)
    else {
        return Err(invalid_options());
    };
    let id = id.to_str().ok_or_else(invalid_options)?;
    let revision = revision
        .to_str()
        .and_then(|text| text.parse::<i64>().ok())
        .ok_or_else(invalid_options)?;
    let record = confirm_local_session_recovery(&PathBuf::from(data_dir), id, revision)?;
    writeln!(
        io::stdout().lock(),
        "{}",
        serde_json::json!({
            "session_id": record.session_id,
            "state": record.state,
            "revision": record.revision,
        })
    )
}

fn invalid_options() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, USAGE)
}
