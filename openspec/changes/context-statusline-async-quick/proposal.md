# 状态简报的用量装配改为异步（去掉 block_on 阻塞桥）

`session-statusline` 的状态简报（`StatusLineRequest`）由 v2 端点
`POST /api/v2/session/{session_id}/statusline` 组装。组装里唯一一处同步等待异步的地方是
`MeterUsage::current_usage`：用量端口是同步方法，而工具清单读取
`ToolCatalogApi::list_tools` 随契约改为异步，于是用 `futures_executor::block_on` 硬等它立即
就绪，源码里留着 `TODO(contracts)` 说明「装配改异步后去掉」。

这段代码跑在 tokio 工作线程上：`block_on` 阻塞的是执行线程本身，工具清单读取一旦真实挂起
（清单契约注释写明它会派发定义变换事件、需要等待监听器），状态栏请求就会把运行时线程一起
卡住。

本次改动只做一件事：把状态简报的用量装配改成异步，删掉 `block_on` 与 `TODO(contracts)`。
调用链 `run` → `load` → 填字段本来全是 `async fn`，同步的只有端口本身；把端口如实改成异步即可，
**不引入缓存**（本仓设计与现有系统都没有「工具清单 TTL 缓存」这一机制，不新增语义）。

## 设计核对（本次复核的结论）

- `cost` 与 `addedDirs` **不由内核填充**：设计把这两个字段定义为客户端随请求体发送的入参
  （`function_spec/tui/feature/design/tui_common/statusline/design.md` §4
  「`StatusLineRequest` 字段（TUI 发送子集）」：`cost` 来源是客户端 `totalCost` /
  `mergeIntervalDuration` / `sessionStartTime` / `diffStore.workingTreeData().stats`，
  `addedDirs` 来源是客户端 `state.workingDirectories`），接口表也把它们列在 `body` 入参
  （`system_spec/内核/服务与编排/系统设计-内核-服务与编排-接口全量表-v2-对内.md` §
  `session.statusline`）。上一版改动里「按自注册单价表 × token 算 cost」「从
  `permissions.additionalDirectories` 填 addedDirs」没有设计依据，已整体删除，回到原样透传。
- 工具清单缓存：设计没有该机制，不实现；只把装配层改为异步。
- `StatusLineRequest` 字段语义不变：本次不新增、不改写任何字段，端点入参与出参与设计一致。

## 架构约束

- 责任田：`crates/core/plugins/context-management/`；外部契约（`core-wire` 的
  `StatusLineRequest` / `StatusLineResponse`）不改。
- 日志只记流程 / 触发 / 错误；注释与文档中文；数字字面量带后缀。
