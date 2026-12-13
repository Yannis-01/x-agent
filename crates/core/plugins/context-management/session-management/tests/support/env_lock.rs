//! 环境变量用例锁：读取进程级环境变量的用例必须串行。

use std::sync::Mutex;

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// 环境变量用例锁的持有者：守卫收进结构体，随用例结束释放。
pub struct EnvCase(
    #[allow(dead_code, reason = "守卫只为持锁存在")] pub std::sync::MutexGuard<'static, ()>,
);

/// 取得环境变量用例锁；中毒的锁只意味着前一个用例 panic，照常串行。
pub fn env_lock() -> EnvCase {
    codeagent_plugin_environment_management::ensure_test_environment();
    EnvCase(
        ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
}
