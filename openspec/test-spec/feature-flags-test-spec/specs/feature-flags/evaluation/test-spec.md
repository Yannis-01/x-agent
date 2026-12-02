# 测试规格 · 特性开关评估

来源为 `feature-flags-p1/specs/feature-flags/evaluation/spec.md` 及设计的接口复核矩阵。

## 被测单元清单

- 求值入口和覆写表（多条件规则）覆盖失败回默认、覆写优先级、远程配置覆写和注册默认。
- 属性表（状态机）覆盖属性读写、采集失败和请求级属性。
- 环境覆写解析（解析器）覆盖进程环境覆写表。
- 保存组求值（多条件规则）覆盖接口复核中的直接求值与缓存求值一致性。

## 测试因子表

| 被测单元 | 因子 | 取值 | 方法论 |
| --- | --- | --- | --- |
| 求值入口 | 命中来源与值 | 无命中、布尔 true、字符串 true、字符串 1、不可解码 JSON、注册值 | 决策表 |
| 覆写表 | 同键的级别 | 三层皆有、逐层清除、Profile Remote 源 | 状态迁移 |
| 属性表 | 写入方与采集结果 | 进程、请求、成功、失败、删除 | 状态迁移 |
| 环境覆写解析 | 对象格式 | 合法对象、截断 JSON | 等价类 |
| 保存组求值 | 组状态 | 不支持的现存组、缺失组 | 等价类 |

## 测试场景

### Test Scenario: S-evaluation-1

- **Given** 没有命中任何覆写、规则或注册值的键
- **When** 通过三个入口求值
- **Then** SHALL 返回 false、调用方默认值和 Default 归因

### Test Scenario: S-evaluation-2

- **Given** 同一开关分别取布尔 true、字符串 true 和字符串 1
- **When** 使用布尔判定与取值入口
- **Then** SHALL 只把前两种判为真，取值入口保留原字符串

### Test Scenario: S-evaluation-3

- **Given** 有效缓存包含布尔、数值、字符串和 JSON 开关
- **When** 分别通过默认、强制、灰度和实验规则命中开关
- **Then** SHALL 返回正确的类型和值，保留来源及命中的实验标识和变体

### Test Scenario: S-overrides-1

- **Given** Session、Process 和 Remote 都为同一键设值
- **When** 求值并依次清除当前优先级最高的覆写
- **Then** SHALL 依次返回对应值与来源，覆写全部撤销后回到远端规则

### Test Scenario: S-defaults-1

- **Given** 键已注册默认值且没有覆写或远端命中
- **When** 读取完整归因并通过泛型入口提供不同的默认值
- **Then** SHALL 保留注册值与 Default 归因，泛型入口使用调用方默认值

### Test Scenario: S-attributes-1

- **Given** 进程采集到一个模型值且请求携带不同模型
- **When** 分别以请求属性和常规属性求值
- **Then** SHALL 优先使用请求模型，后续求值继续使用原进程模型

### Test Scenario: S-attributes-2

- **Given** Core 已注册一个可写入的进程属性
- **When** 写入、读取、采集并删除该属性
- **Then** SHALL 在单字段读取和快照中反映当前值及删除状态

### Test Scenario: S-attributes-3

- **Given** 一个采集器先成功后 unwind，另一个继续返回新值
- **When** 读取快照或求值
- **Then** SHALL 保留失败项的上次值，采纳其他新值，求值继续

### Test Scenario: S-attributes-4

- **Given** 独立 SDK 的属性表包含多种属性
- **When** 批量设置两个属性并删除第三个属性
- **Then** SHALL 只变更指定字段，保留平台值

## 负空间场景

### Test Scenario: S-attributes-neg-1

- **Given** 查询未注册的属性名
- **When** 从属性表获取规范键名
- **Then** SHALL 返回未知属性错误，不读取或写入任意值

### Test Scenario: S-attributes-neg-2

- **Given** 主目录存在能命中部门定向规则的旧用户资料缓存
- **When** Core 启动后评估该规则
- **Then** SHALL 使用缺省部门属性，定向规则不命中

### Test Scenario: S-overrides-neg-1

- **Given** 进程设置非法 JSON 覆写表
- **When** 启动后求值
- **Then** SHALL 跳过整张覆写表并继续从其余来源求值

### Test Scenario: S-evaluation-neg-1

- **Given** 默认注册为 true 的键命中无法解码的远端 JSON 值
- **When** 调用布尔、泛型取值与完整归因入口
- **Then** SHALL 返回 false、该调用的兜底和 Default 归因

### Test Scenario: S-saved_group-neg-1

- **Given** 相同规则分别引用不支持的现存保存组和一个缺失保存组
- **When** 通过直接评估及缓存客户端评估
- **Then** SHALL 在两个入口均让前者不匹配并保留后者规定的 fail-open 行为

## 属性不变式

- 单次传入请求属性不修改进程属性。同键命中的多个值总按 Session、Process、Remote 择一。
- 属性快照和单字段读取反映同一张表。采集失败保留该项已有的值，且其他属性继续刷新。
