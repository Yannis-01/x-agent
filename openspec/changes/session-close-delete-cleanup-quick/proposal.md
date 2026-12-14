# 会话关闭连带下级、删除连带数据目录

## 背景与问题

会话生命周期有两条管线各留一个缺口：

1. **关闭不连带子代理下级**。`SessionApi::close_session` 只销毁被点名的会话：`close_with_reason`
   标记该会话并走 dispose 链，注册表里 `parent_session_id` 指向它的子代理会话原样留着。子代理会话
   由 `agent-coordination` 经 `create_session` 创建（`execute_sync` 建立子会话、`team/lifecycle`
   建立团队成员会话），完成后不做关闭；因此每个子会话都会留在进程级注册表里，父会话关闭也不会
   回收。注册表条目占着消息视图、写锁与元数据门闩，长跑进程里只增不减。
2. **删除不保证清数据目录**。删除管线是「关闭 → 删元数据 → 删转录」，会话数据目录
   `projects/<sanitize(cwd)>/<session_id>/` 的清除依赖转录后端：`JsonlStore::plan_deletion` 找不到
   主转录文件（`state`、路径缓存、`find_session_file`、`find_session_agent_file` 都没有命中）时
   认为「没有东西可删」直接返回，数据目录因此留下。没有主转录文件的会话是真实存在的：
   `disable_persistence` 的会话从不写转录，却会用 `media/` 存附件、用 `subagents/` 存子代理记录；
   主转录先被删掉的会话同理。

## 目标

- `close_session` 关闭一个会话时连带关闭挂在它下面的**全部已登记子代理会话**（`ParentType::Parent`），
  顺序为先子后父；`fork_session` 派生出来的独立分支（`ForkRoot`）不随父会话关闭。
- `delete_session` 返回后该会话的数据目录不再存在，无论它有没有主转录文件。

## 范围外

- 不改契约仓：`SessionApi::close_session` / `delete_session` 签名、`CloseReport` 形状与
  `SessionCloseReason` 的变体都不变；下级继承父会话的关闭原因（不新增「父会话关闭」原因）。
- 不改删除管线里各步骤的先后、`session/next/deleted` 的事件形状与 `release_scope` 的代次语义。
- 不连带删除下级会话的元数据行：下级只被关闭，元数据与父会话数据目录之外的东西不动。
- 不改 HTTP 传输层与 `session-archive` 的等待标题逻辑。
- 未登记的下级（进程重启后尚未打开、或只在磁盘上有转录）不在连带关闭范围内：它们没有内存状态
  可销毁。
- 独立分支会话（`ForkRoot`）的生命周期不变：它有自己的主转录，父会话删了也要能继续读。

## 能力映射

新增能力 `session-lifecycle`（`specs/session-lifecycle/spec.md`）：会话服务的关闭与删除对下级
会话和会话数据目录的责任边界。

## 验收

- 关闭父会话后，它的子会话、孙会话都从注册表移除并各自发布一次 `session/next/closed`（原因与父
  会话相同，顺序为先更深的下级）；父会话的兄弟节点等无关会话不受影响。
- 关闭会话不存在的下级关系时行为不变：重复关闭仍返回 `disposed == false`，未登记会话仍
  `NotFound`。
- 删除没有主转录文件、但数据目录里有 `media/` 或 `subagents/` 内容的会话，删除返回后数据目录
  已不存在；有主转录文件的会话删除行为与变更前一致。
- 目标 crate 的 `cargo fmt` / `clippy` / `check` / 测试通过。
