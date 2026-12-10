//! session-meta-cwd 的业务 trait 接口。

use crate::BoxFuture;
use crate::SessionId;
use crate::session::session_meta_cwd::{CwdChange, CwdError};
use std::path::PathBuf;

/// session-meta-cwd 的业务接口：切换会话的工作目录（`cd`）。
///
/// 工作目录是 session 自身的属性：本插件不保存它，一律经 `SessionApi` 读写当前工作目录
/// （`get_cwd` / `change_cwd`）。创建会话时的工作目录不随之改变，经 `SessionApi::get_create_cwd` 查询。
///
/// 对会话的要求：会话已登记时直接操作；只在存储里、尚未登记的会话（例如服务重启后还没有被
/// 客户端恢复）先经 `SessionApi::open_session` 恢复再操作。`NotFound` 只表示存储里也找不到。
pub trait SessionMetaCwdApi: Send + Sync {
    /// 切换会话工作目录（`cd`）。同一会话的请求经串行锁排队执行，流程为：校验目标目录 → 转录
    /// flush 并迁移到新项目目录 → 经 `SessionApi::change_cwd` 更新当前工作目录 → 把新目录写入
    /// session-meta → 发布 `session/cwd_change` 事件。目标即当前目录时幂等成功、不报错。
    ///
    /// 事件只陈述"工作目录已切换"，不针对任何消费方，由需要响应的插件自行订阅。
    ///
    /// `TODO(trust-check)`：切换前应调用权限检查判断目标目录是否受信任，未受信任且 `trust=false`
    /// 时返回 `NotTrusted`（HTTP 403）。权限检查的接入方式确定前，这里不做信任判断：任何已存在
    /// 的目录都能切换，结果里的 `trusted` 恒为 `true`；`trust` 入参与 `NotTrusted` 错误保留给
    /// 接入后的行为，传输格式不变。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `target_dir`：要切换到的目标目录；纯盘符路径（如 `D:`）先规范化再校验。
    /// - `trust`：是否声明信任目标目录（预留给信任检查，见上）。
    /// # 返回值
    /// 变更结果，含更新后的会话、原目录、新目录及新目录是否受信任。目录不存在或无权限返回
    /// `InvalidDirectory`，目录未受信任返回 `NotTrusted`（信任检查接入后才会产生），会话不存在返回
    /// `NotFound`。转录迁移失败时返回 `Migration`，会话保持原目录、不更新当前工作目录；目录切换后
    /// 会话元数据写入失败时同样返回 `Migration`，并把工作目录与转录一起回滚到原处。两种失败都不留
    /// 半迁移状态。
    fn set_cwd<'a>(
        &'a self,
        session_id: &'a SessionId,
        target_dir: PathBuf,
        trust: bool,
    ) -> BoxFuture<'a, Result<CwdChange, CwdError>>;
}
