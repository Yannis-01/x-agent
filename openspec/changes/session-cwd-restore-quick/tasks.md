## 1. 恢复链路

- [x] 1.1 Write tests：`open` 在 init-only 转录上仍取 init 目录；有 cwd 元数据事实时取最后目录；
  删除事实回退 init；显式覆写优先且数据目录跟随事实目录
- [x] 1.2 Implement `codec`：cwd 元数据常量与 `MetadataChanged` 条目解析（最后一条事实、
  删除与非法值处理）
- [x] 1.3 Implement `lifecycle`：`restore` 收集 cwd 事实，`restored_context` 应用优先级与
  `session_project_dir` 推导
- [x] 1.4 Implement `session_meta_cwd`：常量复用，行为不变

## 2. 查询

- [x] 2.1 Write tests：未登记会话的 `get_session` / `list_sessions` 目录取元数据 `cwd`，
  没有时回退 init
- [x] 2.2 Implement `queries`：抽“当前目录”来源，`Listed::directory` 与 `Facts::from_init` 共用；
  `check_cross_project_resume` 保持既有语义（创建目录）

## 3. 验证

- [x] 3.1 相关 crate 的 `cargo fmt` / `cargo clippy` / `cargo check`、单元与集成测试、
  布局与边界脚本（工作区全量 check 与 `-D warnings` 受既有环境问题影响，见 PR 说明）
- [x] 3.2 黑盒：真实 Core 起停 + HTTP 断言 reopen 后 `GET /session/{id}` 为最后目录、
  再次 `cd` 幂等
- [x] 3.3 创建 PR 并让门禁跑起来，再补黑盒结果：<https://gitcode.com/rit-cac/CodeAgentCore/merge_requests/673>
