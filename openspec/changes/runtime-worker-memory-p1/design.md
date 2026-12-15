# Design

## Context

详见 proposal.md 的 Why。当前 `default_workers` 使用 `parallelism.clamp(1, 8)`。本提交基线为 `9330c492acb4f4a442b4ec6db26d5c98b866cdb7`；本机 Release 空载对照显示默认 worker=8 的工作集/私有字节为 75.11/27.11 MiB，worker=2 为 61.20/24.21 MiB。

### 横切约定

策略: 自主设计
参考源: 无

- 只改变两个环境变量都未设置时的默认 worker 上限。
- 产品变量仍优先并钳制 1..=64；合法 Tokio 原生变量仍原样沿用。
- 非法产品变量可回退到合法原生变量；两者均无效时使用新默认值。
- 低核数设备仍至少使用 1 个 worker。
- 不修改 blocking 线程上限、公开 API、打包 Profile 或插件装配。
- 性能测量只写忽略的 `tmp/startup-memory/`，不作为绕过行为测试的理由。

### 知识路由

tags: []
routed_skills: []

知识路由技能在本会话不可用；本变更不新增依赖。

## Goals / Non-Goals

**Goals:**

- 降低高核数机器的默认启动工作集与私有字节。
- 保留所有显式 worker 配置与非法值回退语义。
- 用单元测试和真实进程 A/B 验证默认值、并发正确性及测量口径。

**Non-Goals:**

- 不承诺固定比例的内存或吞吐收益。
- 不实现动态扩缩容，不修改 dist 发布、模型 catalog、WebFetch、日志或插件 lazy 化。
- 不把并发会话创建测量冒充完整模型推理性能测试。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `crates/core/bootstrap/src/runtime.rs` | 默认 worker 上限与环境变量解析 | `crates/core/bootstrap/src/runtime.rs:39-57` | 1 |
| `crates/core/bootstrap/tests/unit/runtime/tests.rs` | 默认值、覆盖和回退测试 | `crates/core/bootstrap/tests/unit/runtime/tests.rs:1-57` | 1 |

### D1-1. 默认上限调为 2

将 `default_workers` 改为 `parallelism.clamp(1, 2)`。只改默认值，不改变 `workers_from` 的变量优先级或 `RuntimeThreads::from_env` 的其他预算。

备选值 1 的私有字节更低，但两轮并发会话创建均最慢，因此不选。保留 8 虽可避免行为变化，但不能获得实测空载收益。

### D1-2. 单元测试锁定默认值与覆盖边界

更新高核数默认断言为 2，并保留 0/1 核最小值、产品变量优先、合法原生大值和非法值回退测试。新默认测试先在旧实现上失败，再修改实现。

### D1-3. 用真实进程测量空载和有限并发波次

同一 Release 二进制分别使用默认、1、2、4 worker；每个案例使用独立新鲜数据目录，在 ready 后采 5 次工作集/私有字节，并创建 16 个并发会话。16 低于既有每 20 写请求限流容量。

该测量用于审查默认并发的风险，不设未经确认的耗时门禁；所有请求必须成功，线程与内存数据须原样保存。

## Test Design

### 测试策略

- 单元测试: `crates/core/bootstrap/tests/unit/runtime/tests.rs`。
- 系统验证: 使用 `tmp/startup-memory/measure_startup.ps1` 启动真实 Release Core，验证 ready、空载内存及 16 路会话创建。

### Spec → Test 映射

| 行为 | 前置 | Test Function | Type | 期望值 |
|------|------|---------------|------|--------|
| 高核数默认最多 2 worker | parallelism=20，两个变量均缺失 | `worker_default_caps_at_two_and_floors_at_one()` | ut（内部） | 返回 2；依据 runtime.rs 原默认分支 |
| 低核数保留 1 worker | parallelism=0 或 1 | 同上 | ut（内部） | 两种输入均返回 1 |
| 产品变量优先 | product=4、legacy=16、parallelism=20 | `product_variable_overrides_legacy()` | ut（内部） | 返回 4 |
| 合法原生大值不钳制 | product 缺失、legacy=128 | `valid_legacy_value_honored_when_product_unset()` | ut（内部） | 返回 128 |
| 非法产品值回退原生值 | product=abc、legacy=16 | `invalid_product_falls_through_to_legacy()` | ut（内部） | 返回 16 |
| 两者均无效使用新默认 | product=abc、legacy=-2、parallelism=20 | `invalid_or_missing_legacy_falls_back_to_default()` | ut（内部） | 返回 2 |
| 真实进程有限并发波次正确 | 每种 worker 配置、16 个唯一会话 | `measure_startup.ps1 -LoadSessions 16` | sdv | 每个案例 16/16 返回 200，进程无残留 |

## Review Focus

1. **高核数默认与低核数下限**：0、1、8、20 分别返回 1、1、2、2，由默认值单测覆盖。
2. **显式大 worker 配置**：原生 128 不被新默认或产品 64 上限误裁剪，由既有测试覆盖。
3. **非法产品值**：可继续回退合法原生值，由既有测试覆盖。
4. **并发写入正确性**：16 个唯一会话必须全部成功；由真实进程波次覆盖，耗时只作观测。
5. **测量干扰**：默认写限流为 20，不能使用 32 请求结果评价 worker；证据只采用 16 请求波次。

## Risks / Trade-offs

- [较少 worker 可能影响其他高并发业务] → 保留两个显式覆盖入口；在 PR 明确测量范围，不把会话创建外推为所有模型负载。
- [Windows 工作集受分页影响] → 保留原始样本、私有字节和线程数，多次对照，不仅报告单次 WS。
- [低核数行为意外改变] → 0/1 核单元测试确保仍为 1。

## Migration Plan

无需数据迁移。默认部署升级后自动使用新上限；需要原并发的部署可显式设置 `CODEAGENT_TOKIO_WORKER_THREADS=8`。回退本 change 即恢复原默认值。
