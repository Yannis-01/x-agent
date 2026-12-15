use std::ffi::OsString;

use core_bootstrap::cli::dispatch;

#[tokio::test]
async fn product_can_dispatch_version_and_help_on_its_own_runtime() {
    for flag in ["--version", "--help"] {
        assert_eq!(dispatch([OsString::from(flag)], "1.2.3").await.unwrap(), 0);
    }
}
