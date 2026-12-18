//! 会话存储固定在配置根 `<data-dir>/.cac/` 下：全新数据目录启动真实服务后，session-meta 与
//! file-backup 的数据库出现在配置根下，数据目录根下不产生同名文件或目录；旧版本留在根下的存量
//! 文件原样保留、不再读取。

use core_bootstrap::{AssemblyRequest, ShutdownReason, assemble};
use std::{fs, time::Duration};
use tokio::time::timeout;

/// 启动真实服务的最长等待。
const DEADLINE: Duration = Duration::from_secs(120);
/// 预置在数据目录根下的旧版本文件及其内容。
const LEGACY: [(&str, &[u8]); 2] = [
    ("session_meta.db", b"legacy"),
    ("file_history.db", b"legacy"),
];

#[tokio::test]
async fn session_stores_live_under_the_config_home_and_legacy_files_are_left_alone() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().canonicalize().unwrap();
    for (name, bytes) in LEGACY {
        fs::write(data_dir.join(name), bytes).unwrap();
    }

    let request = AssemblyRequest::new(
        &data_dir,
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
    );
    let service = timeout(DEADLINE, assemble(request)).await.unwrap().unwrap();

    let config_home = data_dir.join(".cac");
    for name in ["session_meta.db", "file_history.db"] {
        assert!(config_home.join(name).is_file(), "{name} 不在配置根下");
    }
    assert!(
        !data_dir.join("file_backups").exists(),
        "file_backups 不应出现在数据目录根下"
    );
    for (name, bytes) in LEGACY {
        assert_eq!(
            fs::read(data_dir.join(name)).unwrap(),
            bytes,
            "旧位置的 {name} 不应被改动"
        );
    }

    timeout(DEADLINE, service.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();
}
