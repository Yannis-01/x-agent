# 压缩在引擎阶段失败时也发布 post/compact

## Why

`post/compact` 目前只在候选摘要生成之后发布。`pre/compact` 已经发布，而压缩在引擎阶段失败或被
取消（模型调用失败、摘要为空、超过截止时间、请求令牌被取消）时，订阅 `post/compact` 的插件收
不到任何通知，只能从 `compaction/ended` 或 `compact/completed` 间接得知这次压缩的结局，而这两类
事件的订阅方与 `post/compact` 的订阅方并不重合。只有 `pre/compact` 与 `post/compact` 在成败两种
结局下都成对出现，订阅方才能在每次压缩结束时收到收尾。

## What Changes

- 压缩在 `pre/compact` 之后、候选摘要生成之前失败或被取消时，主流程在返回错误前同样发布一次
  `post/compact`，载荷带失败原因。
- `PostCompactPayload` 新增 `failure: Option<CompactError>` 字段。`candidate` 保持必填：失败时它是
  没有摘要的空壳，`summary` 与 `summary_text` 为空串。新增字段需要构造处补值，目前只有压缩主流程
  一处构造该载荷。
- 失败载荷上的决策一律忽略：订阅方给出 `Abort` 或 `result_override` 都不改变已经失败的结局。
- 失败载荷的发布本身出错（订阅方返回错误）只记一条 warn，不掩盖原始的压缩错误。
- `pre/compact` 自身被中止或出错时仍然不发布 `post/compact`：这两种情况下压缩没有进入引擎阶段。

## Capabilities

### New Capabilities

- `compact-post-failure`: 压缩在引擎阶段失败或被取消时发布带失败原因的 `post/compact`。

### Modified Capabilities

## Impact

- `crates/core/contracts/context-management-contracts`：`PostCompactPayload` 新增 `failure` 字段。
- `crates/core/plugins/context-management/session-management`：压缩主流程 `compact` 拆出引擎阶段的
  候选生成，新增失败载荷的构造与发布；测试放在 `tests/integration/codeagent_compact/`。
- 现有订阅方 `hook-management`（`PostCompact` hook）与 `ecosystem-compatibility`（OpenCode sidecar
  的 `session/compact` After 通知）无需改动即可编译。它们在失败载荷上读到的是空摘要；读取
  `failure` 并透传失败原因由各自的负责人后续处理。
