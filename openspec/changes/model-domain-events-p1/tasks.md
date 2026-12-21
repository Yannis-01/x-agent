# 模型事件文档交付

## 1. 补齐模型域事件和客户端交付规格

文件: `openspec/changes/model-domain-events-p1/proposal.md`、`openspec/changes/model-domain-events-p1/design.md`、`openspec/changes/model-domain-events-p1/specs/model-domain-events/spec.md`、`openspec/changes/model-domain-events-p1/specs/model-event-delivery/spec.md`、`openspec/changes/model-domain-events-p1/tasks.md`、`openspec/changes/model-domain-events-p1/.openspec.yaml`

- [x] 1.1 确认变更范围，区分会话通知、调用日志和上游接入责任 — anchor: openspec/changes/model-domain-events-p1/proposal.md
- [x] 1.2 列出 15 个事件、触发时机、字段与出站路径，说明会话与请求如何关联 — anchor: openspec/changes/model-domain-events-p1/design.md
- [x] 1.3 记录选模、目录、可用性、调用和扩展入口的可观察行为（M01–M14），核对同名模型、第二次故障、失败归属及 JSON 降级（R1、R2、R3、R5） — anchor: openspec/changes/model-domain-events-p1/specs/model-domain-events/spec.md
- [x] 1.4 记录工作区与全局订阅、重试提示和公开结果的行为（S01–S09），核对历史会话字段冲突（R4） — anchor: openspec/changes/model-domain-events-p1/specs/model-event-delivery/spec.md
- [x] 1.5 将每个场景关联到实现入口、测试函数、输入及期望值，注明仍需联调的边界 — anchor: openspec/changes/model-domain-events-p1/design.md
- [x] 1.6 检查变更元数据、规范结构、链接和场景覆盖，运行 OpenSpec 严格校验 — anchor: openspec/changes/model-domain-events-p1/tasks.md

## 2. 公开部署目录事件

- [x] 2.1 在模型域区分整份目录变化、单模型变化和私有目录，保留显式刷新的通知语义 — anchor: crates/core/plugins/model-management/cac-llm/src/model_registry.rs
- [x] 2.2 注册进程级映射，在 SDK 转换层输出旧协议，验证 S10、S11 和历史记录回放 — anchor: crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sdk_event_adapter/conversions/model.rs

## 3. 统一信封与回放

- [x] 3.1 在模型插件筛选公开字段，登记两类目录与六类会话信封，保留原始 UUID 和时间 — anchor: crates/core/plugins/model-management/cac-llm/src/plugin/public_events.rs
- [x] 3.2 复用 Agent Runtime 提供的主会话调用上下文，排除子代理、标题和无会话调用 — anchor: crates/core/plugins/model-management/cac-llm/src/inference.rs
- [x] 3.3 分开转换新重试和运行时失败，核对历史记录与新信封的 SDK 输出 — anchor: crates/core/plugins/interfaces-and-services/sdk-integration/tests/plugin/sdk_event_adapter.rs

### 验证与边界

模型事件验证覆盖新契约序列化、模型插件注册、工作区事件日志和 SDK 转换。兼容性用例检查新旧记录、其他领域的终态错误、无效枚举及会话归属。本地模拟网关覆盖目录刷新、会话选模、正常回复、重试成功与耗尽、连续拒绝和权限恢复，以及流式降级。本次未连接真实企业网关。

复核命令（仓库根目录）

```sh
openspec validate model-domain-events-p1 --strict
openspec status --change model-domain-events-p1
```

真实账号管理器、会话思考设置写入方和企业排队驱动接入时，按 M10–M13 复验。上游接入不在本次任务范围内。
