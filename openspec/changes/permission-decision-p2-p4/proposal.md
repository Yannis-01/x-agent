## Why

权限与审批插件的框架已交付，但权限判断主流程尚未接通：没有六种 permission mode 的决策、没有真实规则的解析与判断、四层判断顺序未实现，审批的超时与拒绝语义也需要按更新后的设计调整。roadmap 见 `openspec/changes/permission-decision-master/roadmap.md`，本 change 覆盖 p2、p3、p4。

## What Changes

本次只交付设计文档，实施任务全部未开始。

- **BREAKING**：`PermissionMode::evaluate` 改为 `evaluate_permission_mode`，接收规则判断结果和路径判断能力；`FrozenToolCall.input` 从字符串改为 JSON 值；`Evaluation` 增加规则结果与路径判断能力。
- 规则：增加规则来源字段、规则字符串解析、内置拒绝与询问规则、命令预处理、Bash/PowerShell 与文件路径的内容匹配，按设计稿顺序产出结果 A。
- 决策：实现六种 permission mode、系统白名单 12 项检查、路径安全检查，并把 `evaluate_permission` 改为"白名单 → 规则 → 模式 → 路径安全"。
- 审批：未配置超时时永不超时；拒绝一个请求时级联拒绝同作用域其他等待中的请求；"始终允许"增加写入配置文件的效果。
- 编排层不再合并多个检查项的结果：一期只有规则这一个检查项，其结果直接交给权限模式；结果为拒绝时立即返回。删除不再使用的结果合并代码。

## Capabilities

### New Capabilities

- `permission-rules-evaluate`: 规则解析、内置规则、匹配与优先级判断。
- `permission-decision-orchestration`: 六种 permission mode、系统白名单、路径安全与四层编排。
- `permission-approval-reply`: Ask 的超时、级联拒绝与始终允许。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

实现集中在 authorization-and-approval L2 crate；公共契约在 core-contracts，Service 包装在 core-services。受影响的现有调用方是同 crate 内的测试与 `permission-framework-p1` 的框架测试，需要随接口变化一起迁移。

三处外部依赖在本 change 内只预留调用位置并用中文 TODO 标注：配置插件的规则读取与规则写入方法、会话模块按 sessionId 查询工作目录的方法、工具模块的 `tool.waterfall` 事件。工具侧代码不在修改范围内。