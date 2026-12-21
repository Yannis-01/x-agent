# 会话创建与查询的 gitBranch 修复任务

## 1. 修复

- [x] 1.1 Locate：真实复现 create/get 无 `gitBranch` 与 `metadata.git_branch`，确认懒落盘跳过写入 + 其他写入物化清除 pending 导致丢失；
- [x] 1.2 Transcript：扩展待落盘登记为内存 transcript 缓冲，首条 user 消息前所有条目进入内存并返回修订回执，读取返回内存视图；首条 user 消息按序物化 init、缓冲条目与本次消息，失败可从断点重试；
- [x] 1.3 Cleanup：移除 `session-meta` 的 pending 缓存/依赖与 flush 监听，恢复普通写入管线；`session-meta-cwd` / `session-meta-gitbranch` 不判断 pending、不维护分支缓存；bootstrap-plan 依赖清理；
- [x] 1.4 Controller：`create_session` 响应派发 `post/session/get` waterfall，`cd` 复用共享 helper；保留 `session-meta/create` 等待订阅方。

## 2. 测试与验证

- [x] 2.1 Transcript 集成：内存缓冲顺序、首条 user 消息物化顺序、内存流式读取、路径/读取/flush/迁移/删除不建文件；
- [x] 2.2 Plugin/HTTP：待落盘查询可见分支与元数据顺序、首条 user 消息后落盘、仅元数据会话不进列表；
- [x] 2.3 真实 Core 黑盒：create 响应、立即 get、PATCH 标题后 get 均返回 `gitBranch` 与 `metadata.git_branch`；真实 `codeagent.exe` HTTP 复验；
- [x] 2.4 Verify：rustfmt、rustdoc、clippy、静态检查、openspec 严格校验；目标测试通过（全量 `session-management` 仅保留 3 项基线 malformed-id 失败）。
- [x] 2.5 Ship：单 commit 更新同一 PR。
