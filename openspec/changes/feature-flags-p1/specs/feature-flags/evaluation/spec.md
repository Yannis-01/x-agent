## Purpose

统一特性开关求值链：业务代码按键取得开关值，值依次来自会话覆写、进程覆写、远程配置覆写、远端规则评估和默认值，一切失败路径回默认值。

## ADDED Requirements

### Requirement: 属性读写与采集隔离
属性接口 SHALL 在同一张值表上执行设置、读取、删除和采集。采集失败 SHALL 保留旧值并继续采集其他属性。

#### Scenario: 写入与删除
- **WHEN** 调用方通过 AttributeStore 写入或删除已注册的进程属性
- **THEN** 单字段读取与完整快照均反映最新值或该属性已移除

#### Scenario: 一个原生 collector 失败
- **WHEN** 一个 collector unwind 且另一个 collector 成功
- **THEN** 失败项保留原值，成功项返回新值，求值继续

#### Scenario: 旧账号缓存存在
- **WHEN** Core 启动且主目录里仍有旧的企业用户资料缓存
- **THEN** 启动时采集的开关属性不使用该资料

### Requirement: 远端值无法解码
命中的远端值无法解码时，`is_on` SHALL 返回 false，泛型取值 SHALL 返回调用方兜底。无匹配时仍检查已注册默认值。

#### Scenario: 注册 true 后命中无法解码的值
- **WHEN** 开关注册 true 默认值，后端返回格式错误的 JSON 值
- **THEN** 布尔结果为 false，泛型取值回落到其调用方默认值

### Requirement: 评估入口失败回默认值
系统 SHALL 提供布尔、取值与完整归因三个评估入口；键不存在、配置缺失、解析失败或服务已退出时，布尔入口返回 false，取值入口返回调用方默认值，完整归因返回默认来源。

#### Scenario: 未知键
- **WHEN** 任何覆写、配置和远端规则都不包含该键
- **THEN** 布尔入口返回 false，取值入口返回调用方默认值，归因来源为默认

#### Scenario: 布尔真值
- **WHEN** 开关值为布尔 true 或字符串 "true"
- **THEN** 布尔入口返回 true；其他字符串（含 "1"）返回 false，取值入口仍返回原字符串

### Requirement: 覆写优先级
系统 SHALL 按 Session、Process、Remote 的顺序取第一个命中的覆写。通过 OverrideStore 注入的条目随进程退出清除。Profile 发布的 Remote 覆写按 Profile 规格跨重启保留。

#### Scenario: 三级同时命中
- **WHEN** 同一键在三个级别都有覆写
- **THEN** 评估返回 Session 级的值并标明来源级别

#### Scenario: 清除后回落
- **WHEN** 清除最高级别的覆写
- **THEN** 评估返回次高级别的覆写；三级都清除后回到远端规则评估

### Requirement: 远程配置覆写与默认值
系统 SHALL 把 Profile 发布的 `feature_flags` 映射当作 Remote 级覆写；没有显式默认值的评估 SHALL 使用已注册的默认值，有显式默认值时使用调用方提供的值。

#### Scenario: 注册默认值
- **WHEN** 某键注册了默认值且无任何覆写和远端命中
- **THEN** 完整归因返回注册值且来源为默认，取值入口的显式默认值不被注册值覆盖

### Requirement: 请求级属性
系统 SHALL 允许调用方为单次评估传入会话、模型等属性而不改动进程属性表；属性采集失败时保留上一次成功采集的值。

#### Scenario: 请求属性优先
- **WHEN** 进程属性表与请求属性对同一属性给出不同值
- **THEN** 该次评估使用请求属性，后续无请求属性的评估仍使用进程属性表

#### Scenario: 未注册属性名
- **WHEN** 以未注册的名称查询规范属性键
- **THEN** 返回错误，不写入或读取任何属性

### Requirement: 进程环境覆写表
系统 SHALL 在首次使用时解析进程环境中的 JSON 覆写表并注入 Process 级覆写，进程生命周期内不重读；内容非法时视为无覆写。

#### Scenario: 非法覆写表
- **WHEN** 环境变量不是合法的 JSON 对象
- **THEN** 不产生任何覆写，评估按其余来源进行，进程不报错
