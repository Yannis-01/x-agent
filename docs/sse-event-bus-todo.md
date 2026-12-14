# SSE 事件总线交付清单

> 历史记录：以下为 2026-12-02 的旧方案和验收记录，不是当前协议。SSE 已改为独立文件 journal，状态快照接口已下线；原 SQL/outbox、权威快照屏障及旧 SDK 恢复类型不再适用。现行说明见 [SSE 事件总线详设](sse-event-bus.md)，不据本历史记录判断本轮验收结果。

更新：2026-12-02。目标见 [详设](sse-event-bus.md)。本文件负责续接和验收，测试通过后才能勾选。旧 SSE 按整体替换处理。

## 当前状态

2026-12-02 对抗复查的五项缺陷已完成修复和回归，R01—R05 均关闭。上一轮 T01—T23 的验收结论已按本轮结果校正；未执行的两项容量基准不作为性能验收通过。

| 修复 | 状态 | 实施与验证 |
|---|---|---|
| R01 订阅恢复 | 已验收 | SDK 全套 102 项通过，含活动会话、历史无游标、快照后续流；TUI 37 项通过 |
| R02 回放原子性 | 已验收 | 存储 166 项通过，含两条 SQL 之间真实并发清理的全局/会话回放 |
| R03 持久提交水位 | 已验收 | 真实写失败回归通过，失败不推进水位、不增加持久缓存，恢复后重试 |
| R04 来源发布顺序 | 已验收 | SQLite 提交事务校验最早未确认来源；同步/异步直接发布防乱序与屏障回归通过 |
| R05 状态监控 | 已验收 | 真实服务 118 项、Web 常规 122 项、Chrome 19 项通过；活跃数真实，积压未采样明确标记 |

详设与审查结论已同步，测试布局、API 生成与一致性检查通过。本轮修复未提交 Git，其他工作保留。

本轮过程：工作区出现外部提交 `338eba8`，部分实现和测试被恢复，导致一次编译失败；已按新基线重施本轮补丁。bootstrap 首次全量 401 通过、1 项备份锁测试失败；新增直接发布回归后，全量重跑 403 项通过，未改备份实现或断言。该单次失败另行观察，保留证据 `tmp/sse-recheck-rust.log`，不归因于 SSE 修复。

最后补齐的缺口：真实模型增量接入、Token 业务负载适配、权威快照完整性校验、会话删除后的连接复查、原有连接指标、新 Web 模块的静态资源路由，以及旧 SSE 测试迁移。故障注入已验证：写回放表失败后 outbox 保留、连接收到降级、屏障拒绝成功；恢复写入后重试完成，插件重启后旧游标触发重建。

续接时先看本清单和实际 diff。旧 SSE 已整体替换，不恢复旧处理器；不提交 Git，不覆盖其它已暂存工作。后续新增需求另列任务，不重复执行已通过的套件。

原根目录中文详设、TODO 和审查报告在续接时已不在工作区，现统一在 docs 保留此实施契约与清单，避免再建多份状态表。

## 上轮任务表（历史结果，以本轮 R01—R05 为关闭依据）

| 编号 | 状态 | 交付项 | 验收重点 |
|---|---|---|---|
| T01 | 已验收 | durable 串行提交 | 并发慢写不乱序，提交水位不提前 |
| T02 | 已验收 | 缓存覆盖判断 | 跨桶淘汰和 cursor=0 回退存储 |
| T03 | 已验收 | 持久确认与降级 | Persisted/LiveOnly、缺口通知、恢复窗口 |
| T04 | 已验收 | 安全清理 SQL | keep 边界与连续 TTL 前缀 |
| T05 | 已验收 | 随机 epoch 和复合游标 | 随机源失败、非法/超前/跨运行游标 |
| T06 | 已验收 | 容量治理 | SSE 自身字节、outbox 保留、屏障租约 |
| T07 | 已验收 | 有界工作线程 | 慢存储/慢 gate 时心跳，128 项排队 |
| T08 | 已验收 | 通道和注册回收 | 无订阅不建通道、独立撤销、panic 隔离 |
| T09 | 已验收 | 上下文持久化 | parent_session_id 跨 SQLite 回放 |
| T10 | 已验收 | 真实业务 outbox | 业务与来源同事务、确认后 ACK、重试去重 |
| T11 | 已验收 | 真实模型增量和最终态 | Token 先到、断线恢复、最终消息入库 |
| T12 | 已验收 | 审批回放 gate | Pending/过期/已处理和注册释放 |
| T13 | 已验收 | 新路由契约 | 所有者/目录、全局白名单、父会话 |
| T14 | 已验收 | 权威快照屏障 | 同事务 H、等待确认 C、完整性和容量 |
| T15 | 已验收 | Rust SDK | 新端点、运行校验、重置与业务事件适配 |
| T16 | 已验收 | Web 与 TUI | 快照重建、清除预览、隔离和重连 |
| T17 | 已验收 | 读取授权 | 外范围拒绝、设备撤权、会话删除收流 |
| T18 | 已验收 | Cordis 代次退役 | 旧 Service 不可发布、在途排空、通道释放 |
| T19 | 已验收 | 服务停机和 Edge | 空闲流、回放中取消和真实服务停机 |
| T20 | 已验收 | 投递观测 | 聚合状态和原连接指标，禁止高基数标签 |
| T21 | 已验收 | 文档校准 | 本详设、模块导读、API 生成和 --check |
| T22 | 已验收 | 最终验收 | 相关套件均通过，失败原因与豁免明确 |
| T23 | 已验收 | 旧实现和持久化清理 | 安全覆盖迁移后移除旧 SSE 及无用产物 |

## 最终验证记录

验收日期：2026-12-02。以下为本轮相关套件结果，不代表整个 Rust workspace 全量验收。

| 范围 | 命令 | 结果 |
|---|---|---|
| 存储 | `cargo test -p codeagent-plugin-session-management --lib storage:: --offline --locked` | 166 通过，包含并发清理与来源乱序 |
| 总线插件 | `cargo test -p codeagent-plugin-sdk-integration --offline --locked` | 58 单元 + 1 契约 + 5 插件通过 |
| 装配与 HTTP | `cargo test -p core-bootstrap --lib --offline --locked` | 403 通过，包含故障水位/缓存与直接发布顺序、屏障校验 |
| 真实服务与模型 | `cargo test -p codeagent-core --test local_service --offline --locked`；`cargo test -p codeagent-core --test integration model_stream_signals:: --offline --locked` | 118 + 10 通过；2 项容量基准忽略 |
| Rust SDK | `cargo test -p core-sdk --offline --locked` | 102 通过 |
| TUI | `cargo test -p agent-client-tui --offline --locked` | 25 单元 + 12 回环通过 |
| Web 常规 | `node --test clients/web/tests/*.test.mjs` | 122 通过；18 项 Chrome 场景由下一项执行 |
| 真实 Chrome | `node --test clients/web/tests/browser.test.mjs` | 19 通过、0 跳过；已先构建本机服务并配置下述环境变量 |
| 新模块路由 | `cargo test -p codeagent-core --test local_service web_shell_is_same_origin_and_api_still_requires_a_credential --offline --locked` | 修复静态资源路由后定向复验通过 |
| 文档与布局 | `python -B scripts/check_test_layout.py`；`python -B scripts/cordis_api_audit/build_api_reference.py` 及同命令 `--check` | 通过 |
| 补丁空白 | `git -c core.safecrlf=false -c core.whitespace=cr-at-eol diff --check HEAD` | 通过 |

Chrome 复验前执行 `cargo build -p codeagent-core --bin codeagent --offline --locked`，设置 `CODEAGENT_TEST_CHROME` 为本机 Chrome 可执行文件，`CODEAGENT_TEST_SERVER` 为本仓 `target/debug/codeagent.exe` 的绝对路径。常规与浏览器结果有 1 项重叠，合计覆盖 140 个不同 Web 用例。

部分本机服务/文件锁测试在沙箱内返回 Windows 拒绝访问，已获准在本机权限下重跑通过。两项容量基准仍按独立性能流程执行；本次验证容量限制的正确性，不声称吞吐或压力指标达标。

## 不提交测试文件后的交付修正

2026-12-02：新增测试文件未入库，源码仍保留 9 处指向这些文件的模块入口，导致干净检出后 rustfmt 报错。已移除这些悬空入口及回放函数中的两个专用测试钩子，生产逻辑不变，不新增测试文件。上方测试数量是此前含本地测试文件的验收记录，不代表当前提交可复现相同覆盖；当前提交不包含这些新增回归。

验证：`cargo fmt --all -- --check`、Git 补丁空白检查及全仓测试路径引用核对通过。三项受影响 crate 的 `cargo test --lib --no-run --offline --locked` 因本机缺少 `cordis-rs` 的指定 Git 依赖缓存而未能完成，未声称编译通过。清理了上述失效入口和钩子，无临时文件或测试文件新增；历史验收记录继续保留用于追溯。

## 清理审查

上轮已删除旧 SSE 处理器、专属编码测试及 19 份临时日志，替代协议已有有效覆盖。2026-12-02 删除 SDK 整合后不再使用的 TUI 游标恢复辅助函数，保留快照校验；新增的故障/并发回归长期保留。本轮清理 10 份已记录结果的日志，保留 `tmp/sse-recheck-rust.log`，用于备份锁单次失败的后续观察。详设、交付审查和本清单用途不同，继续保留；共享构建缓存和其他任务内容保留。清理后复查测试布局、API 文档一致性及 diff 空白。
