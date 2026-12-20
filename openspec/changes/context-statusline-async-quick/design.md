## Context

`session-statusline` 的业务实现在
`crates/core/plugins/context-management/session-management/src/codeagent/session_statusline/`：

- `session_statusline.rs`：`SessionStatusline::run`（端点）→ `load`（组装简报）→ `execute`
  （执行命令），三个入口都已是 `async fn`。
- `settings.rs`：`statusLine` 配置项的声明、解析与读取。
- `command.rs`：子进程执行与响应映射。

唯一同步等待异步的点在 `MeterUsage::current_usage`：`StatuslineUsage` 端口是同步方法，
而 `ToolCatalogApi::list_tools` 契约是异步的，于是

```rust
futures_executor::block_on(catalog.api.list_tools(session_id, None, model))
```

把异步清单压成同步，并留了 `TODO(contracts)`。清单契约的文档写明它「异步返回清单，派发定义
变换事件时需要等待监听器」，所以这条链路随时可能真正挂起；`block_on` 在 tokio 工作线程上
阻塞执行线程，没有安全边界。

### 设计核对

| 设计结论 | 依据 |
|---|---|
| 端点职责是「执行自定义状态栏命令」：读 `settings.statusLine` + 起 `execCommandHook` 子进程 + 发 `session.hook_output` | `system_spec/内核/服务与编排/系统设计-内核-服务与编排-接口全量表-v2-对内.md` §`session.statusline`（L569-L570） |
| `cost` / `addedDirs` 是客户端随请求体发送的入参，内核不计算、不采集 | 同上 L586（`addedDirs`）、L589-L594（`cost`）；`function_spec/tui/feature/design/tui_common/statusline/design.md` §4 `StatusLineRequest` 字段表（`cost` 来源 `totalCost`/`mergeIntervalDuration`/`sessionStartTime`/`diffStore.workingTreeData().stats`，`addedDirs` 来源 `state.workingDirectories`） |
| 状态栏是 token 计量的上层消费方，`get_token` 是统一入口 | `system_spec/内核/上下文/会话/系统设计-内核-上下文-会话-上下文装配与估算.md` L16、L72、L1330 |
| 设置里只有 `statusLine.type/command/padding` 三项，没有单价表 | `system_spec/tui/配置与个性化/statusline-config.md` §4 `settings.statusLine` 配置表 |
| 设计没有「工具清单缓存」机制 | 全库 `statusLine` / 状态栏检索无缓存条目 |

因此本次只保留「装配改异步」这一项，上一版自拟的 `statusLineCost` 单价表、`permissions.additionalDirectories`
回填与相关端口/单测全部删除。

### 横切约定

- 只改上下文责任田：`crates/core/plugins/context-management/session-management/`。
- 不动 `core-wire` 的 `StatusLineRequest` / `StatusLineResponse`，字段语义与形状不变。
- 日志只记流程 / 触发 / 错误；注释与文档中文；函数 < 100 行，数字字面量带后缀。

## Goals / Non-Goals

**Goals**

- 状态简报的用量装配全链路异步，删除 `futures_executor::block_on` 与 `TODO(contracts)`。
- 端口注释写清「工具清单是异步契约」，装配路径上不再有同步等待。
- 装配测试的 `StatuslineUsage` 替身同步改为异步实现。

**Non-Goals**

- 不引入工具清单缓存或 TTL 语义（设计没有该机制）。
- 不改 `cost` / `addedDirs` / `vimMode` 的取值方式：按设计保持原样透传客户端值。
- 不改端点入参、出参与状态栏命令的执行/门控逻辑。
- 不新增跨插件契约，不改 `core-wire`。

## Decisions

### 1. 端口异步化（不是缓存）

`StatuslineUsage::current_usage` 改为返回 `BoxFuture<'a, Option<u64>>`
（`context_management_contracts::BoxFuture`，与同 crate 的 `StatuslineSettings` 同一写法）；
`MeterUsage` 在 `async move` 里 `await` 工具清单，`fill_context_window` 变 `async fn` 由
`load` await。

理由：调用链上三个入口本来就是 `async fn`，同步的只有端口本身。改成异步是把端口对它真实依赖
的描述写准，既不需要缓存与过期语义，也不改变任何字段取值顺序：`window` / `last_usage` 仍是
同步读，`current_usage` 的位置与调用条件不变。

### 2. 删除 `TODO(contracts)`

注释里写清采用的方案与原因（过去在异步运行时工作线程上硬等），避免后来者再补一个阻塞桥。

### 3. `cost` / `addedDirs` 回到透传

按上表依据，这两项是客户端入参。上一版实现（自注册单价表 + 会话累计 token、读合并配置的
`permissions.additionalDirectories`）没有设计依据，删除；简报对这两项保持「请求体原样」。

## Risks / Trade-offs

- **端口多一层装箱**：`BoxFuture` 有一次堆分配；状态栏请求本来就起子进程，开销可忽略。
- **异步化后行为一致**：工具清单缺席/失败仍按空清单估算，`get_token` 仍是唯一入口，简报字段
  取值与改动前逐字一致（装配测试覆盖）。
- **不缓存**：每次请求都会读一次工具清单。与改动前（每次都 `block_on` 读一次）次数相同，
  没有新增开销。

## Migration Plan

无数据迁移、无配置变更：`StatusLineRequest` 形状不变，端点行为不变。

## Open Questions

无。
