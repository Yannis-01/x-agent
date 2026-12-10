//! 生命周期集成套件（骨架）。
//!
//! 前置条件：本插件登记进 contracts/core-plugins.json 并重新生成
//! core-plugin-catalog 后，DESCRIPTOR 才可解析；真实用例还需
//! HYPERSHELL_BIN 指向已构建的二进制。两者就绪前用例保持 ignore，
//! 避免在门禁里产生伪失败。

use std::{num::NonZeroUsize, path::PathBuf, time::Duration};

fn config(binary: PathBuf) -> codeagent_plugin_hypershell::HypershellConfig {
    codeagent_plugin_hypershell::HypershellConfig {
        binary,
        profile: None,
        policy_source: None,
        workspace: std::env::temp_dir(),
        poll_timeout_ms: 200,
        max_in_flight: NonZeroUsize::new(8).expect("nonzero"),
        shutdown_grace: Duration::from_secs(5),
    }
}

#[test]
fn prepare_rejects_relative_binary() {
    let plugin = codeagent_plugin_hypershell::HypershellPlugin;
    let mut invalid = config(PathBuf::from("hypershell"));
    invalid.binary = PathBuf::from("hypershell");
    let error = cordis_plugin_sdk::Plugin::prepare(&plugin, invalid).unwrap_err();
    assert!(
        error.to_string().contains("absolute path"),
        "unexpected error: {error}"
    );
}

#[test]
#[ignore = "requires catalog registration and a built hypershell binary"]
fn daemon_start_and_shutdown_roundtrip() {
    // TODO(P1): 真实生命周期用例——
    //  1. Factory::activate 挂载插件，Service 目录出现
    //     codeagent.process.subprocess
    //  2. spawn(echo) → wait() 拿到退出码 0 与 stdout
    //  3. deactivate 后守护进程退出且报告成功
    //  4. 退役后 resolve/spawn 返回 Unavailable
}
