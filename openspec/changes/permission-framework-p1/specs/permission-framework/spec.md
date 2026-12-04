## Purpose

为工具调用提供以权限模式为必需主干、规则为可选组件的裁决框架，统一返回允许、拒绝或需要确认。工具模块将需要确认的调用交给独立审批服务，权限自身不管理审批请求或等待回复。

实施状态：真实上游事件尚未提供，插件当前仅发布会话服务，内部编排独立验证。下述权限判断场景验证内部业务契约，不代表生产事件入口已完成。

## ADDED Requirements

### Requirement: Required mode and optional rules

The framework SHALL evaluate a required selected mode with zero or more generic policy contributions. The core SHALL have no dependency on rule-specific types, management APIs or implementations, and removing rule contributions SHALL NOT require orchestrator changes.

#### Scenario: Rules are absent
- **WHEN** a valid session submits a request without a rule component
- **THEN** the selected mode still produces a permission decision

#### Scenario: Rules are installed
- **WHEN** a rule component is installed
- **THEN** its result participates in the permission decision

#### Scenario: Rule contribution is removed
- **WHEN** the rule contribution is unregistered and a new request is admitted
- **THEN** mode evaluation continues without invoking the removed contribution or changing the core implementation

### Requirement: Three-state permission result

The framework SHALL return Allow, Deny or Ask and SHALL NOT create approval requests or wait for replies.

#### Scenario: Confirmation is required
- **WHEN** evaluation requires confirmation
- **THEN** it returns Ask and confirmation materials without creating an approval record

#### Scenario: Immediate outcome
- **WHEN** evaluation produces Allow or Deny
- **THEN** it returns that decision without calling approval services

### Requirement: Extensible modes and optional input parsing

The framework SHALL support registered mode implementations and retain raw input, with parsing consumed only when required by the evaluating policy.

#### Scenario: Mode uses only the tool name
- **WHEN** a mode can evaluate using the tool name and session context
- **THEN** a separate tool-specific parser is not required to enter evaluation

#### Scenario: Custom mode is registered
- **WHEN** a new mode is registered and selected
- **THEN** it participates without mode-name branches in the orchestrator

### Requirement: Dynamic mode availability

The framework SHALL discover mode contributions through Cordis and SHALL manage session mode selection and business state compatibility without implementing plugin registration or lifecycle control.

#### Scenario: Mode registered during operation
- **WHEN** a new mode becomes available through Cordis while a session uses another mode
- **THEN** discovery includes the new mode without automatically changing the session selection

#### Scenario: Selected mode removed
- **WHEN** the selected mode is no longer available
- **THEN** evaluation reports mode unavailable rather than silently selecting a different mode

#### Scenario: Selection after mode removal
- **WHEN** a session's mode is unavailable and another available mode is explicitly selected
- **THEN** selection can succeed without calling the unavailable implementation and the session resumes evaluation

#### Scenario: Concurrent session selection
- **WHEN** two mode selections compute candidate states from the same session revision
- **THEN** at most one commits and the other reports a state conflict without overwriting the committed state

#### Scenario: Incompatible mode state
- **WHEN** an available mode cannot interpret the session's stored state schema
- **THEN** evaluation reports incompatibility without reinterpreting the stored state or silently resetting it

### Requirement: Consistent policy composition

The framework SHALL combine independent votes through a fixed reducer and SHALL NOT silently omit an admitted policy when its provider becomes unavailable.

#### Scenario: Vote combinations
- **WHEN** any pair of Allow, Deny, Ask or Abstain votes is reduced
- **THEN** the result follows the complete reducer table in the design, and only final Abstain is normalized to Ask

#### Scenario: Configured policy unavailable
- **WHEN** a required configured policy cannot be invoked through Cordis
- **THEN** evaluation reports failure rather than evaluating with a silently missing policy

### Requirement: Independent permission lifecycle

The permission plugin SHALL have no approval-service dependency and SHALL expose its own permission and session capabilities through Cordis.

#### Scenario: Approval plugin is absent
- **WHEN** permission is mounted without approval
- **THEN** it can still return Allow, Deny or Ask

### Requirement: Deferred upstream event integration

The permission plugin SHALL NOT register a locally invented candidate event as a confirmed upstream event while the provider contract is unknown. The internal evaluation logic SHALL remain independently testable, and pending request/result mappings SHALL be explicitly identified.

#### Scenario: Upstream event contract is unconfirmed
- **WHEN** the permission plugin is mounted before the upstream event contract is supplied and the local candidate event is dispatched
- **THEN** the plugin does not handle that candidate event or fabricate a permission result, and the caller's terminal fallback remains in control
