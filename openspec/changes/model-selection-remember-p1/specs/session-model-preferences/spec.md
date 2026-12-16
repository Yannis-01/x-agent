## ADDED Requirements

### Requirement: 显式记住选择

Core SHALL 只在授权用户明确请求记住并提交会话选模后更新默认值。

#### Scenario: 选择模型后立即离开

- **WHEN** 授权用户在持久会话的 V2 PATCH 请求体中单独提交有效的 model 对象
- **THEN** 会话保存该选择，个人偏好和两层配置分别同步，响应报告三个结果，恢复后保持所选模型

#### Scenario: 欢迎页选择模型

- **WHEN** 创建会话时提交模型，随后用同一模型发送 PATCH
- **THEN** 创建时只初始化会话，在 PATCH 时同步个人偏好和两层配置

#### Scenario: 保留默认偏好

- **WHEN** PATCH 省略 model、传 null 恢复默认，或通过推理请求覆盖本轮模型
- **THEN** 个人偏好和两层配置保持不变

#### Scenario: 项目无法解析

- **WHEN** 授权会话没有可写的注册项目
- **THEN** 选模结果保留，project 为 false，不使用查询参数提供的目录写文件

### Requirement: 项目选择优先

Core SHALL 在新会话未明确选模时优先采用可用的项目选择。

#### Scenario: 项目选择和个人偏好不一致

- **WHEN** 项目中存在有效模型，用户在其他项目更新了个人偏好
- **THEN** 项目新会话继续使用该项目模型，历史会话保持已存选择
