## Context

基础为 storage-foundation-p1 已交付的数据库执行器和主键结构声明。本次用户明确要求主键已存在时修改、不存在时新增，并授权实施。

### 横切约定

主键与字段由业务声明；基础设施执行校验和原子写入。保留 Tokio、受管理连接、预算、取消后排空和未知提交结果隔离机制。新增解释性注释使用中文，遵循用户最新要求。

### 知识路由

沿用基础阶段已读取的 async/事务约定，无新增依赖，不更换运行时。

## Goals / Non-Goals

提供单次受控原子 Upsert，并允许与已有增删改组合为同库事务。不增加业务表，不开放原始连接或 SQL，不改变原有 insert/update 的行为。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 |
|---|---|---|
| contracts/core-contracts/src/storage/backend.rs、types.rs | DatabaseBackend/DatabaseHandle 增加 db_upsert(table, record) -> u64；DbWriteOperation 增加 Upsert | specs/storage-database/spec.md |
| plugins/infrastructure/storage/src/db/mod.rs | 计算请求预算并交给执行器，组合事务统计 Upsert 载荷 | 同上 |
| plugins/infrastructure/storage/src/db/query.rs | 参数化的主键冲突更新语句及类型校验 | 同上 |
| plugins/infrastructure/storage/src/db/transaction.rs | 在现有事务中执行 Upsert，不嵌套提交 | 同上 |
| plugins/infrastructure/storage/tests/db/upsert.rs、db.rs、contract.rs、plugin.rs、storage_process.rs | 真实 SQLite 行为、组合事务、并发、插件调用、句柄委托及 VFS 故障回归 | 同上 |
| scripts/cordis_api_audit/build_native_review.py、api_reference_content.py、生成的 API HTML | 现有统一流程内更新公共方法说明与来源检查点 | AGENTS.md |

上表 Rust 相对路径均位于 crates/core/ 下；测试由 db.rs 引入，不新增 src 内测试。

### 操作语义

db_upsert(table: String, record: DbRecord) 返回受影响行数 u64。所有主键必须显式提供且非 NULL；所有必填字段必须提供，未知字段、非规范列名、类型不符及非有限实数均按已有校验拒绝，不写入数据。支持字符串及联合主键。

不存在时插入：未提供的可空字段为 NULL。存在时仅更新 record 中显式提供的非主键字段；未提供的可空字段保持原值。仅传入主键且结构允许时，已存在记录不写入，返回 0；插入或执行更新返回 1，不以行数区分新增/更新。其他唯一索引冲突报错，不覆盖其他主键的记录。

使用 INSERT ... ON CONFLICT(声明的主键) DO UPDATE/DO NOTHING，在现有 BEGIN IMMEDIATE/COMMIT 中执行。采用显式冲突目标，避免替换删除已有行。并发进程由 SQLite 原生事务锁协调。组合事务调用内部操作函数，整组一次接纳、整组提交或回滚。原有未知结果隔离和不重放规则继续适用。

## Test Design

| 场景 | 输入及字面量期望 | 测试 |
|---|---|---|
| 新增后更新 | sessionid=s1，value 10 后 20；count=1，value=20；未传可空备注保持原值 | sdv_upsert_insert_update |
| 字符串联合主键 | user/session 两个主键；同 session 不同 user 保留两行 | sdv_upsert_composite_key |
| 校验及唯一冲突 | 缺主键、NULL、未知列、缺必填字段、错误类型、其他主键唯一值冲突均失败，原记录保持 | sdv_upsert_validation |
| 仅主键 | 首次影响 1，再次影响 0，count=1 | sdv_upsert_key_only |
| 组合事务 | 前序 Upsert 修改/新增后，后序唯一冲突；整组回滚，错误位置=2 | sdv_upsert_transaction |
| 同主键并发 | 两个独立后端同时保存同一主键，均成功，count=1，最终为任一完整输入版本 | sdv_upsert_concurrent |
| 请求预算 | 单次或组合记录总字节超过 256 时拒绝，count=1，value=10，后续合法保存成功 | sdv_upsert_request_budgets |
| 提交故障 | 组合事务中的 Upsert 遭遇真实 SQLite VFS 同步失败，全部借用隔离，重开后旧记录保留 | sdv_database_unknown_quarantine |

## Validation

先执行新测试确认接口缺失的 RED，再实施 GREEN。执行存储包 fmt/check/test/clippy、公共接口文档生成及 --check、API 回归和布局检查，最后执行 workspace all-targets 测试。运行记录与临时产物仅存放忽略的 target/；本次不重跑已明确后补的平台或实盘故障验收。
