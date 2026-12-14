//! Bridges `AgentCore` runtime environment variables to the local `AgentTUI` binary.

use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{exit, Command};

const REAL_TUI_FILENAME: &str = if cfg!(windows) {
    "codeagent-tui-bin.exe"
} else {
    "codeagent-tui-bin"
};

const CORE_FILENAME: &str = if cfg!(windows) {
    "codeagent.exe"
} else {
    "codeagent"
};

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn SetConsoleCtrlHandler(
        handler_routine: Option<unsafe extern "system" fn(u32) -> i32>,
        add: i32,
    ) -> i32;
}

#[cfg(windows)]
unsafe extern "system" fn ignore_ctrl_events(ctrl_type: u32) -> i32 {
    const CTRL_C_EVENT: u32 = 0;
    const CTRL_BREAK_EVENT: u32 = 1;
    if matches!(ctrl_type, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        1
    } else {
        0
    }
}

fn install_console_ctrl_handler() {
    #[cfg(windows)]
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_events), 1);
    }
}

fn get_non_empty<'a>(vars: &'a BTreeMap<OsString, OsString>, key: &str) -> Option<&'a OsStr> {
    vars.get(OsStr::new(key))
        .filter(|v| !v.is_empty())
        .map(OsString::as_os_str)
}

/// Computes environment variable overrides needed for `codeagent-tui-bin` to connect to
/// an `AgentCore`-launched server (or locate `codeagent.exe` when started standalone).
fn compute_bridge_env_overrides(
    current_env: &BTreeMap<OsString, OsString>,
    fallback_core_exe: Option<&Path>,
) -> Vec<(OsString, OsString)> {
    let mut overrides = Vec::new();
    let mappings = [
        ("CODEAGENT_SERVER_URL", "CODEAGENT_DEV_SERVER_URL"),
        ("CODEAGENT_AUTH_TOKEN", "CODEAGENT_DEV_SERVER_TOKEN"),
        ("CODEAGENT_SERVER_WORKSPACE", "CODEAGENT_DEV_SERVER_DIR"),
    ];

    for (src, dst) in mappings {
        if get_non_empty(current_env, dst).is_none() {
            if let Some(val) = get_non_empty(current_env, src) {
                overrides.push((OsString::from(dst), val.to_os_string()));
            }
        }
    }

    let has_server_url = get_non_empty(current_env, "CODEAGENT_DEV_SERVER_URL").is_some()
        || get_non_empty(current_env, "CODEAGENT_SERVER_URL").is_some();

    if !has_server_url && get_non_empty(current_env, "CODEAGENT_BINARY_PATH").is_none() {
        if let Some(core_path) = fallback_core_exe {
            overrides.push((
                OsString::from("CODEAGENT_BINARY_PATH"),
                core_path.as_os_str().to_os_string(),
            ));
        }
    }

    overrides
}

fn resolve_sibling_tui(exe_dir: &Path) -> PathBuf {
    exe_dir.join(REAL_TUI_FILENAME)
}

fn resolve_parent_core(exe_dir: &Path) -> Option<PathBuf> {
    let candidate = exe_dir.parent()?.join(CORE_FILENAME);
    candidate.is_file().then_some(candidate)
}

fn main() {
    install_console_ctrl_handler();

    let current_exe = match env::current_exe() {
        Ok(p) => p,
        Err(err) => {
            eprintln!("codeagent-tui bridge failed to resolve current executable: {err}");
            exit(1);
        }
    };

    let Some(exe_dir) = current_exe.parent() else {
        eprintln!("codeagent-tui bridge failed to resolve parent directory");
        exit(1);
    };

    let real_tui = resolve_sibling_tui(exe_dir);
    if !real_tui.is_file() {
        eprintln!(
            "codeagent-tui runtime binary not found: {}",
            real_tui.display()
        );
        exit(1);
    }

    let env_map: BTreeMap<OsString, OsString> = env::vars_os().collect();
    let fallback_core = resolve_parent_core(exe_dir);
    let overrides = compute_bridge_env_overrides(&env_map, fallback_core.as_deref());

    let mut cmd = Command::new(&real_tui);
    cmd.args(env::args_os().skip(1));
    for (k, v) in overrides {
        cmd.env(k, v);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("failed to launch {}: {err}", real_tui.display());
            exit(1);
        }
    };

    match child.wait() {
        Ok(status) => exit(status.code().unwrap_or(1)),
        Err(err) => {
            eprintln!("failed while waiting for {}: {err}", real_tui.display());
            exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_env_map(pairs: &[(&str, &str)]) -> BTreeMap<OsString, OsString> {
        pairs
            .iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }

    #[test]
    fn maps_agent_core_env_vars_to_dev_vars_when_unset() {
        let env = to_env_map(&[
            ("CODEAGENT_SERVER_URL", "http://127.0.0.1:41234"),
            ("CODEAGENT_AUTH_TOKEN", "secret-token"),
            ("CODEAGENT_SERVER_WORKSPACE", r"C:\Work\Project"),
        ]);
        let core = Path::new(r"D:\CodeAgentCLI\bin\codeagent.exe");
        let overrides = compute_bridge_env_overrides(&env, Some(core));

        assert_eq!(
            overrides,
            vec![
                (
                    OsString::from("CODEAGENT_DEV_SERVER_URL"),
                    OsString::from("http://127.0.0.1:41234")
                ),
                (
                    OsString::from("CODEAGENT_DEV_SERVER_TOKEN"),
                    OsString::from("secret-token")
                ),
                (
                    OsString::from("CODEAGENT_DEV_SERVER_DIR"),
                    OsString::from(r"C:\Work\Project")
                ),
            ]
        );
    }

    #[test]
    fn preserves_explicit_dev_vars_and_sets_core_fallback_when_standalone() {
        let env = to_env_map(&[("CODEAGENT_AUTH_TOKEN", "ignored-when-no-url")]);
        let core = Path::new(r"D:\CodeAgentCLI\bin\codeagent.exe");
        let overrides = compute_bridge_env_overrides(&env, Some(core));

        assert!(overrides.contains(&(
            OsString::from("CODEAGENT_BINARY_PATH"),
            OsString::from(r"D:\CodeAgentCLI\bin\codeagent.exe"),
        )));

        let env_with_dev = to_env_map(&[
            ("CODEAGENT_SERVER_URL", "http://127.0.0.1:1000"),
            ("CODEAGENT_DEV_SERVER_URL", "http://127.0.0.1:2000"),
        ]);
        let overrides2 = compute_bridge_env_overrides(&env_with_dev, Some(core));
        assert!(overrides2.is_empty());
    }
}
