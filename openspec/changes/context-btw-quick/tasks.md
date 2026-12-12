# 旁路提问插件任务

## 1. 契约与业务实现

文件及依据见 design.md 文件结构表；用户已授权实施，沿用当前 worktree 与中文注释约定。

- [x] 1.1 Write tests：单轮请求形状、前缀复用、进行中消息剥离、工具尝试、空回复、失败映射、空问题、模型缺席。
- [x] 1.2 Contracts：`ContextBtwApi::run_side_question` 改为 `BoxFuture`，文档补齐参数与错误变体口径。
- [x] 1.3 Implement：`prompt.rs`（双锚定指令）、`request.rs`（剥离与 `AdapterCall` 构造、回复提取、用量映射）、`runner.rs`（装配 + 单轮调用 + 判别）。
- [x] 1.4 Implement：`ContextBtwPlugin` 适配器与 `POST /api/v2/session/{sessionID}/side-question` 端点（400/404/200 判别）。
- [x] 1.5 Implement：bootstrap 挂载与退役顺序。
- [x] 1.6 Update：模块导读与 `TODO(...)` 台账（subagent / 思考配置 / 用量缓存写入 / 活动时刻 / 命令层）。
- [x] 1.7 Verify：`openspec validate --strict`、fmt、workspace check、clippy 无新增、crate 测试、边界与测试布局脚本、持久化内容清理审查。
