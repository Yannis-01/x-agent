## Purpose

Core 的远端配置支持启动预热、后台刷新、账号切换重建与代次退出。远端故障时保留可用的本地配置或回退默认值。

## ADDED Requirements

### Requirement: 启动预热与首次刷新
Core SHALL 在启动时同步读入磁盘缓存并立即可判定，随后在后台发起首次刷新。有效缓存与成功刷新分别发布修订，较晚订阅的订阅者可收到当前修订。

#### Scenario: 磁盘缓存命中
- **WHEN** 磁盘缓存存在且远端暂未响应
- **THEN** 服务可以就绪，评估立即使用缓存值，订阅先收到缓存修订，成功刷新再推进修订

### Requirement: 账号切换重建
账号身份变更时 Core SHALL 取消在途拉取，从磁盘缓存重新预热，并以新身份强制全量拉取。在拿到成功或未变更的确认前，后续刷新继续全量。

#### Scenario: 旧请求迟到
- **WHEN** 旧身份的请求在切换后才返回
- **THEN** 其结果不更新内存与磁盘

#### Scenario: 切换后不可达
- **WHEN** 新身份的全量拉取返回不可达
- **THEN** 下一次刷新仍携带新凭据全量拉取；收到未变更后恢复普通版本比较

### Requirement: 可选轮询与退出
定时轮询默认关闭；开启时间隔为配置值加一次性抖动。服务代次退出后 SHALL 停止刷新，拒绝评估与发布，关闭订阅。

#### Scenario: 正常进程入口启用轮询
- **WHEN** 宿主未指定间隔且设置 `FF_ENABLE_AUTO_REFRESH=true`
- **THEN** 进程使用 300 秒默认周期及一次性抖动；未设置或关闭时只在启动和身份变化时请求

#### Scenario: 退出时在途刷新
- **WHEN** 代次退出时仍有刷新请求在途
- **THEN** 请求结果被丢弃，评估返回默认值，发布身份返回 false

### Requirement: 发行版本与启动来源属性
Core SHALL 将发行版构建版本用作 `cli_version`，缺省时使用宿主包版本。Core SHALL 按启动器环境确定 `client_type`，普通 CLI 启动的缺省值为 `cli`。

#### Scenario: 注入非默认版本
- **WHEN** 发布构建为 Core 指定不同于包版本的产品版本
- **THEN** 匹配产品版本的 FlagHub 定向规则能够命中

#### Scenario: 启动环境映射
- **WHEN** Core 由 CLI、SDK、远程会话或 GitHub Actions 入口启动
- **THEN** 开关属性使用对应的 `client_type`

### Requirement: 非必要流量门控
OTLP 导出器 SHALL 在每次导出前读取 `DISABLE_NONESSENTIAL_TRAFFIC` 的评估值；为 true 时不导出。

#### Scenario: 门控开启
- **WHEN** 该开关评估为 true
- **THEN** 正常服务入口不产生 OTLP 导出
