//! session-meta 的会话生命周期门闩接口。
//!
//! session 在 create/open/close 的**同步**路径上驱动门闩（不经过异步事件），session-meta 用
//! 它发放/拒绝元数据操作许可：会话活跃时许可允许写入并更新投影；进入关闭流程后不再发新许可，
//! 关闭方等待在途许可归还，然后清缓存、回收锁槽位。这样既不需要永久"已关闭"墓碑，也不会让
//! 关闭后的写入落到已清理的投影上。

use crate::BoxFuture;
use crate::SessionId;

/// 会话生命周期驱动的元数据门闩。
pub trait SessionMetaLifecycle: Send + Sync {
    /// 登记一次新的活跃代次（create/open 成功后调用），返回本次代次。
    ///
    /// 同 ID 重新打开得到更新的代次；旧代次的迟到操作不会影响新代次。
    fn session_opened(&self, session_id: &SessionId) -> u64;

    /// 置为关闭中并拒发新许可，返回本次代次；会话未登记时返回 `None`。
    ///
    /// 必须在会话注册表的同一临界区内与 `disposed` 标记一起完成，否则检查与标记之间仍能
    /// 插进新的写入许可。重复调用返回同一代次，供被取消的关闭重试收尾。
    fn begin_closing(&self, session_id: &SessionId) -> Option<u64>;

    /// 创建/恢复失败或取消时同步撤销本次代次：不再发放许可，并回收门闩条目。
    ///
    /// 这是失败清理，不等待在途许可；迟到许可的归还按代次不匹配忽略。
    fn session_failed(&self, session_id: &SessionId) {
        let _ = session_id;
    }

    /// 排空该代次的在途许可，然后清内存投影、回收会话锁槽位并删除门闩条目。
    ///
    /// 关闭方在这里等待；等待范围只有真实在途的元数据操作（以及正在执行的
    /// `pre/session-meta-change` hook），不会阻塞后续的读取。
    fn finish_closing<'a>(
        &'a self,
        session_id: &'a SessionId,
        generation: u64,
    ) -> BoxFuture<'a, ()>;
}
