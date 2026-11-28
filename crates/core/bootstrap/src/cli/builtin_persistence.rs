//! 停机维护期间的内建插件操作。确认令牌仅保留在当前 CLI 进程。

use core_bootstrap::{
    BuiltinPersistenceAction, BuiltinPersistenceStatus, BuiltinPluginStatus, BuiltinPluginTarget,
    builtin_plugin_receipt, builtin_plugin_status, confirm_builtin_plugin, preview_builtin_plugin,
};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufRead, Read, Write},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;

pub(super) const USAGE: &str = "codeagent-server builtin-persistence status --data-dir <path>
codeagent-server builtin-persistence disable --data-dir <path> --request-id <id>
codeagent-server builtin-persistence reattach --data-dir <path> --request-id <id>";

pub(super) const PLUGIN_USAGE: &str =
    "codeagent-server builtin-plugin <policy|kernel> status --data-dir <path>
codeagent-server builtin-plugin <policy|kernel> disable --data-dir <path> --request-id <id>
codeagent-server builtin-plugin <policy|kernel> reattach --data-dir <path> --request-id <id>";

pub(super) fn run(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    run_target(BuiltinPluginTarget::Sqlite, USAGE, args)
}

pub(super) fn run_plugin(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let target = match args.next().as_deref().and_then(OsStr::to_str) {
        Some("-h" | "--help") => return writeln!(io::stdout().lock(), "{PLUGIN_USAGE}"),
        Some("policy") => BuiltinPluginTarget::Policy,
        Some("kernel") => BuiltinPluginTarget::Kernel,
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, PLUGIN_USAGE)),
    };
    run_target(target, PLUGIN_USAGE, args)
}

fn run_target(
    target: BuiltinPluginTarget,
    usage: &'static str,
    mut args: impl Iterator<Item = OsString>,
) -> io::Result<()> {
    let invalid_options = || io::Error::new(io::ErrorKind::InvalidInput, usage);
    let action = match args.next().as_deref().and_then(OsStr::to_str) {
        Some("-h" | "--help") => return writeln!(io::stdout().lock(), "{usage}"),
        Some("status") => None,
        Some("disable") => Some(BuiltinPersistenceAction::Disable),
        Some("reattach") => Some(BuiltinPersistenceAction::Reattach),
        _ => return Err(invalid_options()),
    };
    let (mut data_dir, mut request_id) = (None, None);
    while let Some(flag) = args.next() {
        let target = match flag.to_str() {
            Some("--data-dir") => &mut data_dir,
            Some("--request-id") if action.is_some() => &mut request_id,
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
    let data_dir = PathBuf::from(data_dir.ok_or_else(invalid_options)?);
    let request_id = request_id.as_deref().and_then(OsStr::to_str);
    if action.is_some() && request_id.is_none() {
        return Err(invalid_options());
    }
    // 状态查询和写操作统一使用已解析目录，确保认领的是同一个本机实例。
    let directory = fs::canonicalize(data_dir)?;
    let (Some(action), Some(request_id)) = (action, request_id) else {
        return print_status(&builtin_plugin_status(&directory, target)?);
    };
    if let Some(receipt) = builtin_plugin_receipt(&directory, target, action, request_id)? {
        return print_status(&receipt);
    }
    let status = builtin_plugin_status(&directory, target)?;
    let mut preview =
        preview_builtin_plugin(&directory, target, action, request_id, status.revision)?;
    let token = Zeroizing::new(std::mem::take(&mut preview.token));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    let remaining = preview.expires_at_unix_seconds.saturating_sub(now);
    if remaining == 0 {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "确认已过期。"));
    }
    let operation = match action {
        BuiltinPersistenceAction::Disable => "停用",
        BuiltinPersistenceAction::Reattach => "重新挂载",
    };
    let (revision_label, plugin_label, decline) = match target {
        BuiltinPluginTarget::Sqlite => ("持久化", "SQLite 持久化", "未确认持久化变更。"),
        BuiltinPluginTarget::Policy => ("内建插件", "Policy", "未确认内建插件变更。"),
        BuiltinPluginTarget::Kernel => ("内建插件", "Kernel", "未确认内建插件变更。"),
    };
    writeln!(
        io::stderr().lock(),
        "当前{revision_label}修订 {}。{operation}内建 {plugin_label}？请在 {remaining} 秒内输入 yes 确认。",
        status.revision
    )?;
    let mut answer = String::new();
    io::stdin().lock().take(8).read_line(&mut answer)?;
    if !matches!(answer.as_str(), "yes" | "yes\n" | "yes\r\n") {
        return Err(io::Error::new(io::ErrorKind::Interrupted, decline));
    }
    let receipt = confirm_builtin_plugin(
        &directory,
        target,
        action,
        request_id,
        status.revision,
        &token,
    )?;
    print_status(&receipt)
}

fn print_status(status: &BuiltinPluginStatus) -> io::Result<()> {
    let mut output = io::stdout().lock();
    // 旧 SQLite 命令沿用既有输出，目标字段只出现在新的 Policy/Kernel 命令。
    if status.target == BuiltinPluginTarget::Sqlite {
        let legacy = BuiltinPersistenceStatus {
            revision: status.revision,
            phase: status.phase,
        };
        serde_json::to_writer(&mut output, &legacy)
    } else {
        serde_json::to_writer(&mut output, status)
    }
    .map_err(io::Error::other)?;
    writeln!(output)
}
