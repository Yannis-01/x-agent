# DSH 新存储机制与 StoragePlugin 设计对照

状态：设计审阅依据，不是开发授权。核对日期：2026-12-01。

## 结论

**核对对象是 DSH 前前新版实有中的基础执行机制：资源所有权、写入顺序、事务、同步落盘、故障收束和生命周期。** DB/JSONL/File 三能力合入一个通用基础插件，调用方指定不同目录，业务层决定内容和组合；这是用户已明确的目标。新版会话 SQLite 已纳入本次核对，不能再只以通用 KV 后端代表 DSH。

三能力的总体方向符合目标；已有设计在持久化成功回执、事务未知结果隔离和关闭排空方面方向相符。A1组合事务、A2前前追加失败回滚和新追加前自动残尾恢复均已获用户确认，并补入接口、执行与测试设计。各介质的跨进程机制及平台验收见 design.md。

会话表、fork、派生表、归档和业务升级是参考实有的上下文，不是本基础插件的交付要求。此前以是否完整承载 DSH 会话 schema 衡量基础层的比较口径已纠正；业务模型不同本身不是设计缺陷。用户已确认首版不包含业务版本管理和升级流程，该决定保持有效。基础事务执行能力与业务升级流程仍须分清。

## 核对基线与边界

- DSH：`D:/codeDevelopment/rust/deepseek-harness`，提交 `841f76d3c51966375ebed9b25512ebce4ac02079`，2026-11-28；核对时工作区无未提交变更。本次包含会话 SQLite、JSONL、通用 KV、检索索引及附件/大文本文件实有，未只看名称带 storage 的包。
- 本项目：[系统设计](../../../../CodeAgentDesign/system_spec/内核/基础设施/系统设计-内核-基础设施-存储模块.md)、[开发设计](design.md)、specs 与 tasks，以及前前 Rust Core 的 Cordis/既有 SqliteStore 源码。
- 本文为静态源码与既有测试断言核对。没有运行 DSH 测试，没有运行尚未实有的 Rust 存储测试，不声称验证了三平台或机器断电行为。
- 先前遗漏：把 `packages/storage/storage-sqlite` 的 KV 机制概括成整个 DSH 数据库存储，并据此问“业务字段建列还是 DSH key+JSON”。这个二选一不成立，已撤回；不能把通用 KV 无迁移执行器说成新会话 SQLite 没有升级链。

## DSH 的真实关系

```mermaid
flowchart TB
  N[非会话应用数据] --> Domain[storage-domain：类型与校验、内存、写链]
  Domain --> Hub[storage：注册和解析后端]
  Hub --> KJ[storage-json：JSON 文件后端]
  Hub --> KS[storage-sqlite：key/value 行，value 为 JSON]
  S[会话调用方] --> P[session-persistence：会话持久化契约]
  P --> PJ[session-persistence-jsonl：日志、租约和物理恢复]
  P --> PS[session-persistence-sqlite：业务表、事务、租约、升级、派生与归档]
  PS --> Import[调用 JSONL 读取旧历史并导入；不是普通追加双写]
  Query[session-query-sqlite] --> Index[独立可重建的 FTS 索引库]
  A[attachment-local / spill-local] --> F[各自的普通文件实有]
```

新会话 SQLite 直接管理自己的连接、SQL、会话句柄和租约，未通过通用 storage hub 建表或执行事务。应用使用 create/open/read/append/flush/close 等会话 API；内部有 SQL，不等于向调用方提供通用 SQL 接口。README 中允许用外部 SQLite 客户端只读查询业务视图，也不等于基础 API 接收任意 SQL。

附件、大文本也不是漏存了：它们有独立文件后端，并不统一经过上述 KV 后端。其目录、处理、清理策略仍是对应业务提供者的责任。

## 逐项对照

“一致”仅指表中列出的保证；“重组”指把 DSH 内部机制抽到本项目基础插件；“待审”不代表已经批准变更。

| 项目 | DSH 实际行为 | 前前 StoragePlugin 草稿 | 结论及影响 |
|---|---|---|---|
| 基础与业务边界 | 新会话 SQLite 在一个业务提供者内同时管理业务与执行机制，和通用 KV 独立；见 E1/E2 | 业务声明内容、位置、结构，基础统一三种 IO | 重组；符合本项目已确认边界，不能声称 DSH 已有完全相同的统一基础层 |
| 数据库存储形态 | 通用 SQLite 是 key+JSON；新会话 SQLite 有关系表、独立业务列、JSON/压缩载荷和生成列；E2/E3 | 按声明字段建立真实列，不强制 key+JSON | 与新会话库字段建列方向相符；没有因此复制会话表 |
| 表结构表达 | 新会话 schema 有外键、CHECK、默认值、触发器、视图；E3 | 首版仅字段类型、可空性、主键、普通/唯一索引 | 说明前前声明接口的能力边界，不要求实有 DSH 的业务表；底层声明语法是否需要补充另行审视，不以业务表名驱动扩展 |
| 事务组合 | 连接执行器可把一组数据库动作置于同一事务；具体动作由其调用方定义；E4/E5 | 已确认同库组合操作全部提交或撤销；草案db_transaction接收结构化增删改并返回提交后的逐项结果 | **A1已补设计**：借鉴内部执行机制，公共接口为本项目自主设计；不开放任意SQL或业务升级 |
| 完整读改写 | 通用 domain 在自己的写链内更新已校验内存记录；新会话库用专门 SQL/事务维护会话；E4/E6 | BEGIN IMMEDIATE 内读取、FnOnce 计算、写回、提交，其他受控写入不可交错 | 借鉴并增强通用保证，属于自主接口；不是照搬 DSH 某个通用数据库方法 |
| 排序筛选计数 | 通用 KV 公开面不是通用 SQL 查询器；会话库使用业务 SQL/视图，搜索另有类型化 API；E2/E3/E12 | 通用 AND 等值筛选、稳定分页、count | 自主设计；已确认能力，但不能说 DSH 提供相同 DbFilter/db_count 接口 |
| 成功回执 | 新会话 SQLite 显式 append 等待提交及路由发布；receive 只表示活事件接纳，需 flush 等待持久化；E4/E7 | JSONL append 成功即持久化，DB 写入成功在提交后；没有 receive 接口 | 保留持久化保证；不得把 DSH receive 的提前返回移植成基础 append 提前成功。路由发布是业务步骤，本层没有对应步骤 |
| 同库执行与合批 | 单连接同步执行 SQL；不同会话的追加可共用事务，各批有 savepoint；200ms 活事件窗口、256 事件触发、1024 事件组合上限；E4/E7 | 独占数据库 worker；每个单次写命令或调用方操作组一个事务；JSONL 建议 100ms 合批 | 顺序机制相近，吞吐/延迟不等价；调用方原子操作组与多个独立请求共享提交的group commit不是同一能力，后者未自动加入 |
| 跨进程写者 | 会话级租约：POSIX flock、Windows 路径派生内核信号量；竞争写者通常立即拒绝。DB busy 等待 5 秒另算；E8 | JSONL 按文件占用并等待，默认 5 秒；SQLite 另有 busy timeout | JSONL 等待是用户已确认的差异，不是 DSH 原行为；保持两个等待预算独立 |
| 未知事务结果 | COMMIT 报错或 ROLLBACK 失败隔离整个 SqliteStore，后续操作拒绝；E4 | UnknownState 后隔离数据库 worker 与全部借用，不自动重放 | 核心原则一致；普通业务约束失败和未知提交必须分开 |
| JSONL 失败与修复 | append写入/同步失败尝试截回原长度并同步；首次新追加前执行已识别残尾修复，默认物理日志还可为Zstd帧；E9 | 已确认前前失败回滚以及新追加前独占修复历史未完成尾行；中间坏行拒绝，普通read不修改 | 前前失败恢复和追加前处理时机已对齐；普通JSONL没有DSH的Zstd帧/会话格式恢复，不能宣称物理格式等价 |
| 故障后重试 | DSH活事件缓冲可保留失败批次，暂停自动排程，后续显式checkpoint重试；未知DB结果仍拒绝；E7/E9 | 基础层不自动重放；JSONL已确认恢复后允许后续独立操作，未知恢复隔离 | 不把允许新请求继续误写成自动重试旧批次；上层缓冲策略不纳入本次基础层 |
| 表结构升级 | 会话提供者自己拥有版本和 from/to 步骤，打开事务内执行 1→2→3；E10 | 已确认首版无业务版本/升级流程，不兼容返回 Conflict，原结构和数据保留 | 有意不纳入本次基础范围；升级规则属于业务，未来所需基础执行接口另行设计 |
| 损坏恢复 | 会话 SQLite 有 replace/report 策略；默认可把坏库及关联制品移开后创建空库，锁和升级失败不能作为损坏替换；E11 | 不自动移库、创建空库替代或决定业务恢复策略 | 重组边界；不能由基础层擅自采用 DSH 会话恢复默认值 |
| 派生/冷存储/迁移 | 有会话派生表重建、JSONL 导入与路由、闲置归档、按需恢复和 compact；E5/E10/E11 | 三介质基础层不实有这些会话策略 | 业务能力不纳入；此结论不表示其底层事务需求已经被本层全部满足 |
| 普通文件 | storage-json 先同步同目录临时文件再替换，多个进程最后完成替换的版本生效。见 E13。 | 沿用原子替换与最终版本语义。 | Windows 目录项发布细节仍需按项目平台验证。 |
| 生命周期 | 排空会话句柄、导入/归档/重建等任务后关闭连接，汇总清理错误；E4/E5 | 拒绝新接纳，真实排空三个介质，关闭占用；旧代次不能复活 | 核心方向一致；具体代次门禁要适配前前 Rust Cordis，不能照搬 TS effect 示例 |
| 资源身份与配额 | DSH 提供者各管自己的路径和资源，没有统一的三介质物理资源登记器与本草稿配额集合；E2/E5/E8/E13 | 公用 ResourceRegistry、别名归并、DB sidecar 保护、请求/队列/总字节预算 | 本项目新增设计，须独立证明；不能挂“参考 DSH”后省略平台方案和测试 |

## 前前 Core 的实际接入限制

1. **既有主库不是新插件的空白数据库。** `session-management` 已有 `SqliteStore`、真实业务事务、只读连接池、SQLx 迁移及健康/恢复链路。新 `codeagent.storage` 首版用独立数据库验证，不得再打开同一主库的独立 writer；将来接入须单独处理所有权、连接池、迁移和恢复门禁。依据 C1/C2。
2. **Cordis 示例确实有过期 API。** 系统设计原先写 ApplyContext/ctx.effect；前前为 PluginRunContext/ctx.defer(label,...)/ctx.provide(...)?。本轮已修正文档示例，不修改 Cordis 迁就旧示例。依据 C3。
3. **新 L2 需同步工程基线。** 当前 Core 有 29 个身份、22 个 MVP 和 7 个预留身份。登记 storage 后核验 30 个身份、23 个 MVP 和 7 个预留身份。依据 C4。

## 基础设计中已定位的问题

以下记录设计发有、用户确认状态及后续建议；仍然只修改文档，不执行实有：

1. **A1：组合事务已确认并补设计。** 用户选择“要，基础层提供这种保证”：一次保存多条数据，要么全部成功，要么全部撤销。已补DbWriteOperation/db_transaction草案、执行与错误结果以及D11–D13测试设计；BEGIN/COMMIT/ROLLBACK由底层执行，动作及组合由调用方决定。DSH的SqliteStore::transaction是新版会话SQLite内部私有方法，公共结构化操作组是本项目抽出的接口，不冒充DSH已有公共接口。不出借连接、不接收任意SQL、不加入业务升级；提交/回滚未知时明确隔离，不虚称已撤销。
2. **A2：前前失败回滚与追加前恢复均已确认并补设计。** Q5b采用独占下记录原长度、失败后truncate+sync，确认恢复则本次失败/后续可继续，未知则隔离；Q5c新追加前独占移除历史未完成尾行并同步，保留所有完整合法行，普通read不修改，中间损坏拒绝。J04/J09/J10/J11覆盖前前失败、屏障和历史尾部的不同依据。保留显式repair但不强制调用方先调用它；不自动删除完整坏行，不自动重放失败内容，不扩大为会话格式或压缩帧转换。
3. **A3 同介质的跨进程处理**。按用户确认的方向，SQLite 沿用原生事务锁，JSONL 沿用 DSH 单写者租约并按有有决定等待 5 秒，File 沿用 DSH 原子替换。
4. **A4：部分平台保证目前只有目标，没有完整实有方案。** 尤其 SQLite 最终按路径打开，与“父目录绑定、检查后目标绝不切换”的强保证之间仍有接口缺口；先 canonicalize 再复验不能消除复验前可能产生的写入。Windows 文件发布、替换与锁跨替换保持也须确定实际 API。应写出原语、适用文件系统、失败阶段和可复有验证方式，再冻结设计，不让“参考 DSH”替代证明。

性能项单独记录：DSH 的 DB group commit/savepoint 与 200ms 活事件窗口，和本草稿逐命令 DB 提交及建议 100ms JSONL 合批不同；这不直接证明正确性缺陷，不能把性能等价前成已经验证。容量建议也不是 DSH 原样默认值。

## 源码依据

下列为已核对的源码入口和关键位置，不是另建的前前 Rust API 清单；DSH 的版本固定为上述提交。

| 标识 | 文件与位置 | 支撑事实 |
|---|---|---|
| E1 | [通用 storage 组](D:/codeDevelopment/rust/deepseek-harness/packages/storage/README.zh.md:10)、[会话持久化提供者](D:/codeDevelopment/rust/deepseek-harness/docs/subsystems/persistence.zh.md:357) | 两个家族、各自的文件/数据库提供者 |
| E2 | [通用 SQLite](D:/codeDevelopment/rust/deepseek-harness/packages/storage/storage-sqlite/src/index.ts:102)、[后端契约](D:/codeDevelopment/rust/deepseek-harness/packages/storage/storage/src/backend.ts:54) | KV 表与公开面 |
| E3 | [新会话 schema](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/resources/sql/schema/v3.sql:4)、[只读外部 SQL 说明](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/README.zh.md:55) | 业务列、约束、生成列、视图及查询入口区别 |
| E4 | [初始化](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/sqlite.ts:396)、[事务](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/sqlite.ts:476)、[组合提交](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/sqlite.ts:1239)、[关闭](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/sqlite.ts:1460) | SQL 配置、事务结果、savepoint、清理顺序 |
| E5 | [业务服务组装](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/persistence.ts:47)、[历史导入](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/migration.ts:14)、[派生表](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/derive.ts:28) | 自有执行器、导入路由、业务派生 |
| E6 | [domain 完整更新](D:/codeDevelopment/rust/deepseek-harness/packages/storage/storage-domain/src/domain.ts:375) | domain 的内存更新与写链，不能充前跨进程 SQLite 更新证明 |
| E7 | [调度常量](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/sqlite.ts:49)、[接纳与追加](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/sqlite.ts:1551)、[缓冲失败保留](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/buffer.ts:75) | receive/append/flush、合批及显式重试区别 |
| E8 | [租约](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/lease.ts:72)、[Windows 实有](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/win32.ts:151) | 会话跨进程写锁、竞争拒绝与释放 |
| E9 | [JSONL 追加/屏障](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-jsonl/src/storage.ts:191)、[恢复与追加](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-jsonl/src/storage.ts:323)、[失败截回](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-jsonl/src/index.ts:1529) | 持久回执、修复、失败处理 |
| E10 | [版本](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/schema.ts:8)、[升级链](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/migrations/index.ts:29)、[升级步骤契约](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/migrations/types.ts:22) | 业务自有升级流程及打开事务 |
| E11 | [损坏恢复策略](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/src/sqlite.ts:283)、[归档与整理说明](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/README.zh.md:92) | 事实库策略不能从索引重建或基础 IO 推断 |
| E12 | [搜索库独立性](D:/codeDevelopment/rust/deepseek-harness/packages/session-query/session-query-sqlite/README.zh.md:77)、[搜索 schema](D:/codeDevelopment/rust/deepseek-harness/packages/session-query/session-query-sqlite/src/schema.ts:103) | 独立可重建 FTS 索引 |
| E13 | [完整文件替换](D:/codeDevelopment/rust/deepseek-harness/packages/storage/storage-json/src/atomic.ts:25)、[附件存储](D:/codeDevelopment/rust/deepseek-harness/packages/attachment/attachment-local/src/index.ts:160)、[大文本文件写入](D:/codeDevelopment/rust/deepseek-harness/packages/spill/spill-local/src/store.ts:109) | 普通文件实有与业务位置责任 |
| E14 | [组合提交测试](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/tests/group-commit.spec.ts:34)、[未知结果测试](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/tests/unknown-outcome.spec.ts:1)、[升级测试](D:/codeDevelopment/rust/deepseek-harness/packages/session/session-persistence-sqlite/tests/schema.spec.ts:842) | 既有行为断言，仅阅读，未运行 |
| C1 | [Core 连接与事务](D:/codeDevelopment/rust/CodeAgentCore/crates/core/plugins/context-management/session-management/src/storage/core.rs:50)、[迁移](D:/codeDevelopment/rust/CodeAgentCore/crates/core/plugins/context-management/session-management/src/storage/migration.rs:69) | 已有主库执行链及读池 |
| C2 | [Core SQLite 业务 Service](D:/codeDevelopment/rust/CodeAgentCore/crates/core/plugins/context-management/session-management/src/plugin/storage.rs:19) | 复用已验证连接、代次许可与恢复入口 |
| C3 | [Plugin](D:/codeDevelopment/rust/CodeAgentCore/crates/cordis/cordis-rs/src/plugin.rs:44)、[defer](D:/codeDevelopment/rust/CodeAgentCore/crates/cordis/cordis-rs/src/resources.rs:370) | 前前 Rust Cordis 接入形态 |
| C4 | [插件数量门禁](D:/codeDevelopment/rust/CodeAgentCore/scripts/check_ssot_layout.py:10) | 前前身份数量与保留项 |

## 保留与清理

本文件保留为本次设计复审的人工维护依据；业务层参考保留供后续接入。没有生成测试输出、临时脚本或备份，没有删除其他活跃变更的文件。核对只修改设计文档，所有实施任务保持未勾选。
