## Purpose

让 auto 模式的操作分类和审批风险解释使用模型侧解析出的小模型，调用方只负责查询角色并把结果传给模型调用接口，不在调用方重复实现回退。

## ADDED Requirements

### Requirement: Resolve the small model before each permission model call

系统 SHALL 在 auto 分类和风险解释每次调用模型前，调用模型选择服务的 `resolve_role(ModelRole::Small, 会话, 作用范围)`，并把返回的模型作为本次模型调用的目标。系统 SHALL NOT 在调用方判断小模型是否存在，也 SHALL NOT 自行选择其他模型代替查询结果。

#### Scenario: Small model is configured
- **WHEN** 模型目录里声明了 `Small` 角色的模型，并且它与默认模型不同
- **THEN** 发给模型的请求使用 `Small` 角色的模型，不使用默认模型

#### Scenario: Model side falls back
- **WHEN** 模型目录里没有声明 `Small` 角色，模型选择服务按自身规则返回了另一个可用模型
- **THEN** 发给模型的请求原样使用该返回模型，调用方不再另行挑选模型

#### Scenario: Role resolution fails
- **WHEN** 模型选择服务返回错误，或者服务尚未挂载
- **THEN** 本次调用报告“模型不可用”，不发起模型请求；auto 模式保持现有的分类器不可用处理，风险解释返回 `permission.explain.model_unavailable`

### Requirement: Pass the session to role resolution

auto 分类 SHALL 传入当前判断所属的会话 ID；风险解释 SHALL 传入审批请求所属的会话 ID，审批请求没有会话时传空。作用范围在没有更高来源时使用启动器范围。

#### Scenario: Auto classification carries its session
- **WHEN** auto 模式对某个会话里的一次工具调用进行分类
- **THEN** 角色查询收到的角色是 `Small`，会话 ID 是该会话

#### Scenario: Explanation carries the approval session
- **WHEN** 对一个属于某个会话的审批请求生成解释
- **THEN** 角色查询收到的角色是 `Small`，会话 ID 是该审批请求的会话

#### Scenario: Session is not known to the model side
- **WHEN** 带会话查询时模型选择服务返回“会话不存在”
- **THEN** 不带会话再向模型选择服务查询一次并使用其结果；用哪个模型仍由模型选择服务决定

#### Scenario: Approval without a session
- **WHEN** 审批请求没有会话 ID
- **THEN** 角色查询收到的会话为空，作用范围是启动器范围

### Requirement: Keep waiting limits unchanged

角色查询 SHALL NOT 改变两项能力现有的等待上限。

#### Scenario: Limits after the change
- **WHEN** 小模型在 9 秒后回复
- **THEN** 风险解释成功，auto 分类仍按模型运行时的 8 秒策略失败
