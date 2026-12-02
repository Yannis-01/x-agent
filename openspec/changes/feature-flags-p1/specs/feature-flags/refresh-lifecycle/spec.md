## Purpose

Core 的远端配置支持启动预热、项目密钥鉴权、后台刷新与代次退出。远端故障时保留可用的本地配置或回退默认值。

## ADDED Requirements

### Requirement: 启动预热与首次刷新
Core SHALL 在启动时同步读入磁盘缓存并立即可判定。配置了 FlagHub 项目密钥和后台地址时，Core 在后台发起首次刷新。有效缓存与成功刷新分别发布修订，较晚订阅的订阅者可收到当前修订。

#### Scenario: 磁盘缓存命中
- **WHEN** 磁盘缓存存在且远端暂未响应
- **THEN** 服务可以就绪，评估立即使用缓存值，订阅先收到缓存修订，成功刷新再推进修订

### Requirement: 项目密钥与离线降级
Core SHALL 使用 FlagHub 项目密钥进行远端请求鉴权。项目密钥按宿主显式设置、`FF_SDK_KEY` 环境变量、构建期常量的顺序解析。缺少项目密钥时 SHALL 保持离线，并按可用的覆写、缓存和默认值评估。

#### Scenario: 未登录时配置项目密钥
- **WHEN** 未登录的 Core 配置 FlagHub 后台和项目密钥
- **THEN** 后台版本与配置请求使用项目密钥的 Bearer 头

#### Scenario: 缺少项目密钥
- **WHEN** Core 未配置项目密钥但启动环境带有登录令牌
- **THEN** Core 继续按可用的本地值评估，FlagHub 后台不收到请求

### Requirement: 可选轮询与退出
定时轮询默认关闭。开启后间隔为配置值加一次性抖动。Core 在 SDK 提交远端配置前 SHALL 检查服务代次是否已结束。代次退出后 SHALL 停止刷新，评估回退默认值，关闭订阅。

#### Scenario: 正常进程入口启用轮询
- **WHEN** 宿主未指定间隔且设置 `FF_ENABLE_AUTO_REFRESH=true`
- **THEN** 进程使用 300 秒默认周期和一次性抖动。未设置或关闭时只在启动时请求

#### Scenario: 退出时在途刷新
- **WHEN** 代次退出时仍有刷新请求在途
- **THEN** 请求被取消，评估返回默认值，订阅关闭

### Requirement: 发行版本与启动来源属性
Core SHALL 将发行版构建版本用作 `cli_version`，缺省时使用宿主包版本。Core SHALL 按启动器环境确定 `client_type`，普通 CLI 启动的缺省值为 `cli`。

#### Scenario: 注入非默认版本
- **WHEN** 发布构建为 Core 指定不同于包版本的产品版本
- **THEN** 匹配产品版本的 FlagHub 定向规则能够命中

#### Scenario: 启动环境映射
- **WHEN** Core 由 CLI、SDK、远程会话或 GitHub Actions 入口启动
- **THEN** 开关属性使用对应的 `client_type`

### Requirement: 非必要流量门控
开关服务可用时，OTLP 导出器 SHALL 在每次导出前读取 `DISABLE_NONESSENTIAL_TRAFFIC` 的评估值。为 true 时暂停导出。Core 启动中或只读维护时如果没有可用的开关服务，SHALL 暂停远端导出并继续写本地日志。正常关停及显式启动清理 SHALL 先保存门控决定，再退役开关服务。

#### Scenario: 门控开启
- **WHEN** 该开关评估为 true
- **THEN** 正常服务入口不产生 OTLP 导出

#### Scenario: 开关服务装配与关停
- **WHEN** Core 等待开关服务装配、以无开关服务的只读模式运行，或在关停时已保存门控结果
- **THEN** 无开关服务时暂停远端导出，已保存关停结果时按该结果完成最后导出
