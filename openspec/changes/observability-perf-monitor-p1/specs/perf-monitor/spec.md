# Spec Delta

## Purpose

交付 `perf-monitor` 插件：五条 `/api/v2/perf/*` 路由按 `old_perf.md` 的行为基线 1:1 复刻，采样器、环形缓冲与 JSONL 持久化随插件交付，工具/模型/存储三类调用以 span 事件进入时间线与热点聚合。

## ADDED Requirements

### Requirement: 五条 v2 路由

插件 SHALL 在 `/api/v2` 前缀下登记 `perf.status`、`perf.enable`、`perf.disable`、`perf.timeline`、`perf.hotspots` 五条路由，契约与响应结构使用 `core-openapi` 的既有声明与 `core-wire` 的既有 DTO；`/api/v1/perf/*` SHALL 保持未注册（404）。插件未挂载时五条路由 SHALL 返回 503 与声明文案。

#### Scenario: v2 路由可调用

- **WHEN** 插件挂载后请求 `GET /api/v2/perf/status`
- **THEN** 响应 200，正文含 `enabled`、`sampleIntervalMs`、`logPath`、`logSizeBytes`、`bufferedEvents`、`recentSample` 六字段

#### Scenario: v1 前缀 404

- **WHEN** 请求 `/api/v1/perf/status`
- **THEN** 响应 404

#### Scenario: 未挂载 503

- **WHEN** 插件未挂载时请求任一 `/api/v2/perf/*` 路由
- **THEN** 响应 503，错误信封含声明的不可用文案

### Requirement: 启停幂等与缓冲保持

`enable` SHALL 幂等：已启用时直接返回成功，不重复启动采样任务。`disable` SHALL 幂等并取消采样任务、重置 CPU 基准，且 SHALL NOT 清除环形缓冲中的既有事件。启停响应的 `message` SHALL 固定为 `"Perf monitor enabled."` 与 `"Perf monitor disabled."`。

#### Scenario: 连续 enable 幂等

- **WHEN** 依次调用两次 `POST /api/v2/perf/enable`
- **THEN** 两次均返回 200 且 `enabled=true`，环形缓冲只增加一次立即采样的 sample 事件

#### Scenario: disable 后历史可查

- **WHEN** 启用产生事件后调用 `POST /api/v2/perf/disable`
- **THEN** `bufferedEvents` 不归零，`timeline` 仍返回禁用前的事件

### Requirement: 采样与启动语义

采样器 SHALL 在 `enable` 时立即采样一次（首条 `cpuPct` 为 0）再按 `sampleIntervalMs` 周期采样；sample 事件的 `module` SHALL 为 `"process"`，`pid` 为进程 ID，`ts` 为毫秒时间戳；`heapUsed`、`heapTotal`、`external`、`arrayBuffers` SHALL 为 0，`eventLoopLagMs` SHALL 省略。`CODEAGENT_PERF_MONITOR` 为真时插件 SHALL 只置启用门（埋点照记、状态显示已启用）而不启动采样器（D10）。采样任务 SHALL 不阻止进程退出并随插件代次退役取消。

#### Scenario: 环境变量只置门不启采样

- **WHEN** 以 `CODEAGENT_PERF_MONITOR=true` 激活插件且未调用 enable
- **THEN** `status.enabled=true`，`recentSample=null`，埋点事件照常进入缓冲

#### Scenario: CPU 基准语义

- **WHEN** enable 后首条采样到达
- **THEN** 该条 `cpuPct=0`；disable 再 enable 后首条 `cpuPct` 仍为 0

### Requirement: 时间线窗口与截断

`timeline` SHALL 按 `last` 窗口过滤（`^(\d+)([smh])$`），格式无效时 SHALL 不过滤且返回 200；`limit` 缺省 50、上限 200，SHALL 取窗口内最后 `limit` 条；`total` SHALL 为窗口内事件总数（截断前）。`hotspots` SHALL 仅聚合 span 事件，按 `module:name` 分组统计 `count`、`totalMs`、`maxMs` 并按 `totalMs` 降序，`limit` 缺省 20、上限 50；`totalSpans` SHALL 为窗口内 span 事件总数。

#### Scenario: 无效窗口不过滤

- **WHEN** 请求 `GET /api/v2/perf/timeline?last=abc`
- **THEN** 响应 200，`events` 为缓冲区全部事件

#### Scenario: 热点聚合降序

- **WHEN** 窗口内有多个 `tools` 与 `model` 的 span
- **THEN** `hotspots` 按 `totalMs` 降序排列，`totalSpans` 等于窗口内 span 数

### Requirement: 请求校验与错误信封

未知 query 字段与 `limit` 非正整数 SHALL 返回 400（`config.invalid_request`，错误信封带校验详情）；鉴权 SHALL 由宿主访问中间件按方法完成（GET=读、POST=写），插件 handler SHALL 只读取鉴别结果。错误响应正文 SHALL 使用与既有 SDK 客户端兼容的错误信封结构。

#### Scenario: limit 非正整数拒绝

- **WHEN** 请求 `GET /api/v2/perf/timeline?limit=0`
- **THEN** 响应 400，错误信封 `error.code="invalid_request"`

#### Scenario: 未知 query 字段拒绝

- **WHEN** 请求 `GET /api/v2/perf/hotspots?foo=bar`
- **THEN** 响应 400

### Requirement: 环形缓冲与 JSONL 持久化

环形缓冲容量 SHALL 默认 1000（`CODEAGENT_PERF_MAX_RING_EVENTS` 覆写），满时丢最旧。`logPath` 非 null 时事件 SHALL 逐条追加 JSONL；文件超过阈值（默认 20MiB，`CODEAGENT_PERF_MAX_FILE_BYTES` 覆写——旧系统该变量未消费，本实现生效为有意偏差）SHALL 轮转为 `<pid>_1.jsonl`；清理任务 SHALL 以 12 小时周期执行 7 天 / 200 文件 / 1 小时三重清理并保护活跃文件。写盘失败 SHALL 只记录诊断不影响缓冲与业务。查询 SHALL 只读内存环形缓冲。

#### Scenario: 缓冲容量淘汰

- **WHEN** 缓冲容量为 3 且连续推入 4 条事件
- **THEN** 缓冲保留最后 3 条

#### Scenario: 轮转与清理

- **WHEN** 主 JSONL 超过阈值
- **THEN** 产生 `<pid>_1.jsonl`，主文件重新开始；清理周期内超期文件被移除且活跃文件保留
