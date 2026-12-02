# 测试规格 · 刷新与退出

来源为 `feature-flags-p1/specs/feature-flags/refresh-lifecycle/spec.md` 及设计的接口复核矩阵。

## 被测单元清单

- 首拉与代次退出（状态机）覆盖本地预热、后台拉取、项目鉴权和取消。
- 轮询配置（多条件规则）覆盖环境开关与宿主显式覆盖。
- Core 启动属性（多条件规则）覆盖注入版本、包版本回退及启动来源。
- FlagHub HTTP 响应（解析器）覆盖远端超时、响应上限与鉴权分类。
- OTLP 门控（多条件规则）覆盖真实启动入口中的非必要流量开关。

## 测试因子表

| 被测单元 | 因子 | 取值 | 方法论 |
| --- | --- | --- | --- |
| 首拉与退出 | 刷新状态 | 已预热、请求挂起、不可达、未变更、退出 | 状态迁移 |
| 项目密钥 | 项目密钥与登录环境 | 配置项目密钥、缺少项目密钥、有继承登录令牌 | 决策表 |
| 轮询配置 | 环境与显式间隔 | 未设置、开、关、宿主指定正数、宿主指定零 | 决策表 |
| 轮询计时 | 抖动后的周期 | 最短周期前、最晚周期后 | 边界值 |
| 发行版本 | Core 构建配置 | 只含包版本、显式注入产品版本 | 等价类 |
| 启动来源 | 启动环境 | 缺省、SDK、远程、GitHub Actions | 决策表 |
| FlagHub HTTP | 结果与资源限制 | 200、401、超限、显式 timeout 大于默认 | 等价类和边界值 |
| OTLP 门控 | 开关值 | true、false | 决策表 |
| OTLP 门控 | 服务状态 | 未绑定、可用、已冻结 | 状态迁移 |

## 测试场景

### Test Scenario: S-warm_refresh-1

- **Given** 磁盘已有快照，首拉暂未返回
- **When** 启动 Core 并订阅修订，随后后台正常返回
- **Then** SHALL 立即按缓存求值，服务可就绪，订阅收到已发布快照且成功刷新推进修订

### Test Scenario: S-warm_refresh-2

- **Given** 磁盘带有当前远端版本号，特性表为空
- **When** 进程刷新，后端可返回有开关的配置
- **Then** SHALL 继续拉取同版本配置，并发布包含开关的快照

### Test Scenario: S-project_key-1

- **Given** Core 配置 FlagHub 后台和项目密钥，且无已登录账号
- **When** 启动并拉取远端配置
- **Then** SHALL 在版本与配置请求使用指定的 Bearer 凭据

### Test Scenario: S-project_key-neg-1

- **Given** Core 带有继承登录令牌且缺少 FlagHub 项目密钥
- **When** 启动后评估开关
- **Then** SHALL 使用本地缓存和默认值，FlagHub 后台不收到请求

### Test Scenario: S-polling-1

- **Given** 未设置、关闭或显式开启轮询的独立进程
- **When** 解析实际启动配置
- **Then** SHALL 仅在环境显式启用且宿主未指定间隔时使用 300 秒，宿主正数间隔优先，零禁用

### Test Scenario: S-polling-2

- **Given** 已启用 300 秒轮询且首拉完成
- **When** 把时钟推进至最短抖动时间前，再推进至最长抖动时间后
- **Then** SHALL 前一刻无轮询，后一刻已经发起轮询

### Test Scenario: S-product_version-1

- **Given** 分别用宿主包版本和注入的非默认产品版本构建 Core
- **When** 正常启动入口评估按当前发行版本定向的 FlagHub 规则
- **Then** SHALL 匹配本次构建使用的 `cli_version`

### Test Scenario: S-launcher_type-1

- **Given** Core 启动配置子进程带有 SDK、远程会话、GitHub Actions 标记或缺省环境
- **When** 解析进程属性
- **Then** SHALL 映射到对应的 `client_type`，GitHub Actions 标记优先于远程会话和 SDK

### Test Scenario: S-telemetry-1

- **Given** 正常 Core 入口接入回环采集器和 FlagHub 后台
- **When** 分别在开关 true 与 false 下启动、产生度量并退出
- **Then** SHALL 仅在开关 false 时导出

### Test Scenario: S-telemetry-2

- **Given** Core 的 OTLP 门控尚未绑定开关服务
- **When** 绑定后读取开关，再于关停前冻结当前决定
- **Then** 绑定前暂停外发，绑定后按开关决定，冻结后保持最后一次决定

### Test Scenario: S-http_timeout-1

- **Given** SDK 配置超过默认值的正数超时且 HTTP 请求还未完成
- **When** 调用真实 HTTP 客户端
- **Then** SHALL 使用显式超时

## 负空间场景

### Test Scenario: S-publication-neg-1

- **Given** HTTP 已收到非空配置，宿主判定这次发布已失效
- **When** SDK 尝试提交配置
- **Then** SHALL 不更新内存或磁盘快照

### Test Scenario: S-polling-neg-1

- **Given** 开关服务代次退出时仍有请求在途且有存活订阅者
- **When** 释放远端响应并调用评估入口
- **Then** SHALL 停止刷新、关闭订阅，评估回退默认值

### Test Scenario: S-http_body-neg-1

- **Given** 带鉴权的请求收到声明超限的 401 响应
- **When** 客户端分类结果
- **Then** SHALL 认定鉴权失败，不读取或解析错误响应体

### Test Scenario: S-http_body-neg-2

- **Given** 成功响应的内容超过限制，分别由 Content-Length 与分块流呈现
- **When** 客户端读取配置
- **Then** SHALL 按不可用降级且不更新缓存

## 属性不变式

- SDK 拒绝提交许可时保留此前的内存与磁盘快照。
- 固定周期抖动在同一个运行实例内保持一致。
