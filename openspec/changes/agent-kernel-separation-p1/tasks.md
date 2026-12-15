## 1. AgentKernel 架构边界重构

文件: 契约仓 `agent-core-spec`、`core-contracts`、`agent-runtime-contracts`；`crates/common/agent-core-kernel`；`agent-kernel/src/plugin/kernel_adapters`；`agent-kernel/src/loop/kernel.rs`；清单及验收测试。

- [x] 1.1 验证纯协议的旧路径类型身份、序列化及依赖边界 — anchor: 契约仓 `agent-core-spec/tests`。
- [x] 1.2 提取纯协议并保留兼容导出 — anchor: `agent-core-spec/src/agent_kernel` ← 原 `core-contracts/src/agent_kernel` 与 `agent-runtime-contracts/src/agent_kernel`。
- [x] 1.3 迁移唯一循环及纯摘要库 — anchor: `agent-core-kernel/src/loop/driver.rs::LoopDriver` ← 原 `agent-kernel/src/loop/driver.rs::LoopDriver`。
- [x] 1.4 实现宿主授权、持久事件和旧扩展转接 — anchor: `plugin/kernel_adapters` ← 原 `LoopDriver::decide_or_approve`、`publish`、`lifecycle_hook`。
- [x] 1.5 验证无产品上下文宿主、真实持久恢复及门前/门后故障；保持旧扩展差分行为 — anchor: `tests`，参照 design.md Test Design。
- [x] 1.6 更新清单及默认分支契约依赖，提交配套契约 PR 与 !454；Core 本 PR 不合并 — anchor: `Cargo.toml` / `Cargo.lock`。AgentContracts !119 已由用户完成合并，正式锁定契约主线 ecfe505f。
- [ ] 1.7 完成最终清理、格式、文档、全目标编译、布局、边界、契约和 CI 内存检查；只有实测通过才记录为通过 — anchor: `bot-gate.toml` / `.ci/ci.yml`。

## 2. 设计剩余交付项与发布依赖（未交付）

- [x] 2.1 配套 AgentContracts !119 经评审进入默认分支后，更新 Core Git 锁定；禁止提交本机路径覆盖。正式 `cargo metadata --locked --offline` 与 `cargo check --workspace --all-targets --locked --offline` 均通过。
- [ ] 2.2 完整目标 v1：ConversationId 与输入块接纳、RunIntent、强类型字符串计数器、Active/Waiting 原因及 AuthorizationEnvelope；需要显式兼容迁移，当前保持旧序列化。
- [x] 2.3a 门前令牌无法重建时提交 PreparationDeferred 并挂起，后续恢复不伪造 Failed 或门后 Unknown。
- [x] 2.3b 公开审批查询及答复逐次核验当前认证主体；宿主恢复核验当前可信主体与持久绑定一致。
- [ ] 2.3c 将生产 host-local 装配替换为完整主体、租户及会话访问策略；统一恢复入口重新认证，覆盖撤权及会话访问变化。
- [ ] 2.3d 版本化规范摘要及旧摘要迁移；现有确定性 JSON 摘要不等同完整 RFC 8785，必须覆盖 UTF-16 键序和浮点数测试向量后再切换。
- [ ] 2.4 Linux CI 重跑全仓差量门禁与真实进程 PSS；Windows 本机结果不能替代该验收。
- [ ] 2.5 JSONL 输入按 input_id/operation_id 幂等落盘后接纳，RunStore 记录确认修订；事实导出按 source_fact_id 去重并持久推进检查点，覆盖各提交点崩溃恢复。
- [ ] 2.6 基础设施 storage 提供能表达读谓词与原子执行门的事务契约，run-store-sqlite 经该契约复用事务能力；当前独立 rusqlite 实现不视为已满足此条。
- [ ] 2.7 完整旧标识、审批与许可版本迁移；未消费旧许可重新确认，Unknown 持续对账，兼容读取及保留策略经切流/回退验证后退役。

2026-12-15 验证：受影响五插件全目标测试 854 项通过、0 失败、1 个辅助用例忽略；Bootstrap 内核范围最终回归 48 项通过；宿主适配、Facade、Coordination 最终集成回归合计 39 项通过；此前生产 E2E 14 项通过，原生嵌入与插件装配共享夹具 11 项通过。新接纳测试覆盖同键异输入/绑定冲突及重复恢复不重复派发；恢复测试覆盖跨主体拒绝且快照不变。最终全仓全目标 locked 编译通过；全仓文档生成成功，受影响八包开启 missing-docs 后无失效链接，三个新库无文档诊断。相对 master 的 219 个 Rust 文件逐文件格式检查通过。实际插件边界、测试布局和 SSOT 布局通过；边界检查器自身 93 项通过；BotMetric 比较无新增问题。均使用忽略的本地契约覆盖，不能据此宣称正式 CI 通过。配套契约 PR !119，提交 3b269e7。

2026-12-15 正式依赖修复：!119 已进入契约默认分支，Core 的 20 个契约包统一锁定 ecfe505f，Cordis 提交保持不变。未使用本地覆盖的 locked 依赖解析、全仓全目标编译及五插件全目标测试通过（854 通过、0 失败、1 个辅助用例忽略）；相对当前 master@d1c1abd 的 227 个 Rust 文件逐文件格式检查通过。正式构建的 OpenAPI 程序已成功导出 v1、v2 和内部类型，并验证 Rust SDK 生成；布局、插件边界、Schema/Proto 检查及 OpenSpec 严格校验通过。全仓文档、宿主集成及 Linux CI 仍需完成最终验收，不以本机结果代替 Linux PSS。

清理审查：删除本轮已失效的 extract_kernel.py、refactor_driver.py、fix_presenter_access.py 及误抓的登录页 ci-2287-console.log。联调配置、锁文件备份、测试证据及基线导出用于尚未关闭的正式依赖和 Linux CI 验收，继续保留在忽略目录；旧增量缓存已迁移保留，未删除用户原始工作区成果。

2026-12-15 构建 #2371 跟进：Cargo 原始日志显示编译完成且进程成功时，不再因 BotGate 的警告策略失败丢失完整目标覆盖；真实编译失败、超时及基础设施故障仍不能认证覆盖。全仓文档命令仅在各自 checkout 的 locked/offline 元数据证明列出了全部 workspace 成员时，才允许跨新增 crate 比较，保留其他检查参数和全部诊断；包子集、重复包、不同特性、元数据不可读及超时均保守拒绝认证。默认无参数、无私有启动配置的共享 TUI launcher 使用当前线程 Tokio 运行时，只挂载命令宿主、框架、TUI 和登录适配；Core、standalone 和其他命令沿用原多线程运行时及完整装配。

本轮本地验证：门禁及报告 Python 回归 64 项（通过，含 2 项 POSIX 专用跳过）；运行时范围 12 项、命令宿主 5 项、设置 CLI 集成 4 项通过；真实 Windows 进程验证共享冷启动、重复连接、参数转发、同一 resident 在 TUI 退出后存活、standalone 退出及 TUI 失败报告通过。正式依赖全仓全目标 locked/offline 编译通过；相对 master@53caca93 的 234 个变更 Rust 文件格式检查通过；插件边界、测试布局、SSOT、插件目录和 Schema/Proto 检查通过。

2026-12-15 构建 #2399 跟进：用户提供的日志确认，81956b06 与 master@eb264f8 预合并后在 prepare 阶段退出，未运行 Cargo、文档比较及 Linux PSS；不是这些后续检查的通过或失败结论。master 新增的 external-wire 继承正式契约仓 boundary-wire，但依赖边界检查器未登记该包，且 Cargo.lock 的新条目遗漏 Git source。已将 master@d50a4733 同步到本 PR 分支，无文本冲突；仅增加 boundary-wire 契约包登记与 ecfe505f 来源锁定，不放宽 SSH 仓库限制，不升级其余锁定依赖。新增回归先复现合法来源被误拒绝，再验证正式来源通过、错误仓库/HTTPS/未批准包仍拒绝。准备阶段四项结构检查、边界检查器 94 项、门禁报告 64 项（2 项 POSIX 跳过）、Schema 17 项、Proto 7 项（1 项跳过）及 external-wire 边界集成 7 项通过；AgentKernel 全目标 214 项与运行时续推 22 项通过；相对新 master 的 224 个 Rust 变更文件格式检查通过。新 Linux CI 仍需验收，1.7、2.4 保持未完成。

本次清理审查：删除两份中间 Cargo 元数据快照，保留 #2399 复现、最终检查、回归和 PR 更新证据，供尚未关闭的 Linux CI 验收使用；既有基线检出与缓存仍需保留。

最终最小锁文件下，全仓全目标 locked/offline 编译通过，正式契约包共 21 个，均锁定 ecfe505f，无路径覆盖。另对未修改的 master@d50a4733 原样源码归档运行完整 locked/offline 依赖解析，退出 101，确认同一缺失 Git source 的基线故障；CI 生成基线 SDK 会运行 locked Cargo，因此本 PR 的修复不能替代基线本身的修复，需要独立最小修复先进入 master，才能重新验收差量比较。

基线前置修复已提交 AgentCore !545（534ef726），仅涉及 Cargo.lock、边界检查器及其回归三个文件。master 的旧契约 e32987aa 不含 boundary-wire；前置修复统一锁定含该包且保持旧 AgentContext 接口的契约主线 52b08897，避免提前引入本 PR 的 AgentPresenter 迁移。该独立分支实际 OpenAPI v1/v2 导出、含内部类型的 Rust SDK 生成、全仓全目标 locked/offline 编译、边界检查器 93 项、external-wire 集成 7 项及四项结构检查通过。其提交接入 !454 后，Cargo.lock 和检查器的文本冲突已解决，保留本 PR 的 ecfe505f 与纯内核约束；接入前后生产代码、锁文件和回归文件内容相同。两个 PR 均未合并到 master，仍需先行评审 !545 再重新验收 !454。前置分支的生成物、失败与最终验证日志继续保留在忽略目录供验收使用。

扩大测试的历史结果也保留：81956b06 的 Bootstrap 全库 411 通过、14 失败、5 忽略，失败涉及旧会话路由及模型目录。独立检出 master@53caca93 并使用其原始 e32987aa 契约锁重建，全库 359 通过、15 失败、5 忽略；该次 14 个失败均在基线复现，旧的固定 CLI 插件计数已修正。这是该固定基线的归因结果，不代表本次新 master 的全库验收。既有产品 CLI 和共享 CLI 套件通过 Cargo 启动曾分别出现 1 项和 2 项 Windows 拒绝访问；最终直接执行同一 Cargo 生成的集成二进制，9 项全部通过。独立进程探针还验证了完整管理帮助和终端失败报告，不隐藏失败记录。Linux PSS 和新 CI 比较结果仍待验收，1.7、2.4 不勾选；不放宽阈值，不屏蔽诊断，不删除 Jenkins 阻断意见。临时进程夹具、失败日志及缓存用于上述未关闭验证，继续保留在忽略的 tmp/pr454 与既有 target 中。
