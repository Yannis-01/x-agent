//! Windows 任务卸载和本地收据收束。

use super::{Action, Manager, OsStr, Path, instance_lock_held, io, receipt::Receipt};

pub(super) fn uninstall(
    manager: &Manager,
    directory: &Path,
    expected: &str,
    run: &impl Fn(&Path, &[&OsStr]) -> io::Result<bool>,
    query: &impl Fn(&Path, &[&OsStr]) -> io::Result<Option<Vec<u8>>>,
    stop: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let receipt = Receipt::new(directory);
    if manager.windows_task_absent(query)? {
        // 上次可能已删除任务但还没移除收据，只有已释放实例锁才收束。
        if instance_lock_held(directory)? {
            return Err(io::Error::other("managed service instance is still active"));
        }
        return receipt.remove(expected);
    }
    manager.verify_execution(expected, query)?;
    manager.require_windows_task(query)?;
    // 先禁止新的登录触发，再等待已有进程排空。
    manager.disarm(run)?;
    stop()?;
    manager.verify_execution(expected, query)?;
    manager.apply(Action::Uninstall, None, run, query)?;
    receipt.remove(expected)
}
