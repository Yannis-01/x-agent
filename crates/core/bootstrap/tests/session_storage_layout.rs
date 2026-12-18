//! 会话存储直接使用数据根目录 `<data-dir>/`：全新数据目录启动真实服务后，session-meta 与
//! file-backup 的数据库出现在数据根目录下。

use core_bootstrap::{AssemblyRequest, ShutdownReason, assemble};
use std::{fs, time::Duration};
use tokio::time::timeout;

/// 启动真实服务的最长等待。
const DEADLINE: Duration = Duration::from_secs(120);

#[tokio::test]
async fn session_stores_live_under_the_data_root() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().canonicalize().unwrap();

    let request = AssemblyRequest::new(
        &data_dir,
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
    );
    let service = timeout(DEADLINE, assemble(request)).await.unwrap().unwrap();

    for name in ["session_meta.db", "file_history.db"] {
        assert!(data_dir.join(name).is_file(), "{name} 不在数据根目录下");
    }

    timeout(DEADLINE, service.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();
}
