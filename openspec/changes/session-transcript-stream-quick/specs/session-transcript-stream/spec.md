## ADDED Requirements

### Requirement: 转录层只读原始事件

`read_events` SHALL 返回落盘（追加）顺序的**原始条目**，SHALL NOT 做视图重放：`op`（插入 / 删除 / 替换 / 回退 / 压缩）、压缩边界与回退边界都原样返回。`ReadOptions` SHALL 只保留逐条开关（`skip_file_history_snapshots` 与既有的 `confirmed`），链视图开关 SHALL 移除。branch 形态的会话 SHALL 把父会话基线拼在本会话记录之前（剔除分支指针与父会话 init）；这属于记录拼接，不是视图重放。

#### Scenario: 读取包含删除操作的转录
- **WHEN** 转录里依次写入消息 m1、m2 与删除 m2 的 `op`
- **THEN** `read_events` 按文件顺序返回 m1、m2 与 op 三条记录，不返回删除后的视图

#### Scenario: branch 形态的基线拼接
- **WHEN** 读取首行是基线指针的 branch 转录
- **THEN** 返回父会话基线记录（剔除分支指针与父会话 init）加本会话记录，顺序为落盘顺序

### Requirement: 流式读取原始条目

`TranscriptApi` 与 `TranscriptStoreBackend` SHALL 提供 `read_events_stream(target, params: ReadStreamParams, chunk: ReadChunk)`：按落盘顺序读取原始条目，`ReadStreamParams` 提供 `select`、`key_values`、修订区间、`limit`（整条流条目上限，从 `direction` 一端截取）、`direction`、`skip_file_history_snapshots`；`ReadChunk` 支持 `Single`（每项一条）、`Batch(n)`（每项最多 n 条）、`Bytes(n)`（每项按落盘行累计最多 n 字节且至少一条）、`Full`（不分块一次读完），`Bytes(0)` 等价于不设字节上限。两个方法 SHALL 是必需方法，契约仓 SHALL NOT 提供实现。

#### Scenario: 按落盘顺序流出
- **WHEN** 以默认参数调用 `read_events_stream`
- **THEN** 流按文件顺序返回全部原始条目，不返回视图

#### Scenario: 三种分块与全读
- **WHEN** 分别以 `Single`、`Batch(2)`、`Bytes(1)`、`Full` 读取同一条转录
- **THEN** 分别得到逐条、两两成批、逐条（每行超过 1 字节）、一次性交完

#### Scenario: branch 转录
- **WHEN** 对首行是基线指针的转录调用 `read_events_stream`
- **THEN** 流以一个 `BackendError` 项结束，调用方改用 `read_events`

### Requirement: 有界缓冲读取

实现 SHALL 按固定大小的读缓冲逐段读取文件，同一时刻只驻留一个读块、一条待解析行与待交付批次；SHALL NOT 先全量 `read_events` 再分块。生产批次 SHALL 通过有界通道交付，消费方丢弃流后生产者 SHALL 停止读取。单行长度 SHALL NOT 受读缓冲大小限制：正向跨缓冲读完整行、反向跨块拼完整行，超过读缓冲的半行同样按半行丢弃规则处理。

#### Scenario: 大文件取首批
- **WHEN** 对一个远大于读缓冲的转录取第一个批次
- **THEN** 已读入的字节数明显小于文件总大小

#### Scenario: 消费方提前停止
- **WHEN** 消费方在读完第一个批次后丢弃流
- **THEN** 生产者在下一次交付失败后退出，不再继续读文件

### Requirement: 正向与反向

`Forward` SHALL 从文件开头按追加顺序逐行读取；`Backward` SHALL 从文件尾部按块回扫、块内从右往左切行并按逆序产出。文件末尾没有换行结尾的半行 SHALL 被丢弃；首条可解析记录 SHALL 声明当前格式版本，否则流以一个 `Err` 项结束。没有行内修订号的旧格式 SHALL 在正向按已解析条数、反向按预扫描的记录总数编号；分支基线指针 SHALL 不占修订号。

#### Scenario: 反向读取
- **WHEN** 以 `direction = Backward` 读取 5 条转录
- **THEN** 流出顺序为第 5 条到第 1 条，`limit` 从第 5 条这一端截取

#### Scenario: 末尾半行
- **WHEN** 文件最后一行没有换行结尾
- **THEN** 该半行被丢弃，之前的完整行正常流出

#### Scenario: 旧格式反向
- **WHEN** 转录行没有行内修订号
- **THEN** 反向读取先统计可解析记录数，再从末尾按总数递减编号

#### Scenario: 单行超过读缓冲
- **WHEN** 某一条目的 JSON 行超过 1 MiB（含文件首行或末行）
- **THEN** 正向与反向都完整读出该行，内容不截断；超过一块的半行仍被丢弃

#### Scenario: 解析前剔除未选中行
- **WHEN** `select` 排除了某类条目（或 `skip_file_history_snapshots` 生效），且该行带顶层行内修订号
- **THEN** 读取方只按行内顶层 `type` / `subtype` 判定并丢弃该行，不做 JSON 解析；类别与 `EntryType::from_disk` 一致；旧格式、分支指针或无法可靠判别的行仍走完整解析

### Requirement: 会话层视图重放

`op` 重放（`insert` / `delete` / `replace` / `rewind` / `compact`）SHALL 由会话层执行：`session::replay` 按文件顺序把原始条目重放成消息视图，`ReplayOptions` 只保留 `keep_dead_branches` 与 `keep_pre_compact`；`post_compact_only` SHALL 被移除（压实的替换区间不一定是全部历史消息，按最后一个压缩边界截断会丢失边界之后的消息），默认重放全部记录。展示与检索 SHALL 用 `keep_pre_compact`，导出 SHALL 用 `keep_dead_branches + keep_pre_compact`，恢复 / 分支 / recap SHALL 用默认重放；取 init 时 SHALL 按 `SessionInit` 过滤而不重放整份转录。

#### Scenario: 删除操作生效于视图
- **WHEN** 会话展示读取一条含删除 op 的转录
- **THEN** 视图里不出现被删除的消息，`read_events` 仍返回原始 op 与被删除消息

#### Scenario: 压缩前的历史
- **WHEN** 展示或检索读取含 `compact` op 的转录
- **THEN** 视图保留压缩前的消息（`keep_pre_compact`），压缩边界与摘要按 op 语义插入

#### Scenario: 不再有只读压缩边界之后的模式
- **WHEN** 调用方需要压缩之后的消息
- **THEN** 读取完整历史并按会话视图重放，不再提供 `post_compact_only` 截断

### Requirement: `read_events` 复用流式读取

`read_events` SHALL 通过流式接口（`ReadChunk::Full` 或 `Bytes(0)`）把原始条目读完，再执行逐条过滤与 `limit` 截取；文件读取 SHALL 与流式读取共用同一条有界读路径。`select` 与 `skip_file_history_snapshots` SHALL 下推到流式读取以在解析前剔除未选中的现代行；文件头（格式版本、分支基线）SHALL 先于流过滤探测，不能被过滤掉。`read_events` 的返回内容 SHALL 为原始条目。

#### Scenario: 一次性读取
- **WHEN** 调用 `read_events`
- **THEN** 底层用 `Full` 流式读完原始条目，按 `select` / `key_values` / 区间 / 跳过快照过滤并截取

### Requirement: 既有视图行为不变

会话层的消息视图（展示、搜索、恢复、分支、导出、摘要）SHALL 与变更前一致；转录层返回原始条目是本次的唯一行为变化，视图重放移到会话层后结果不变。

#### Scenario: 视图回归
- **WHEN** 执行既有的展示 / 搜索 / 恢复 / 分支 / 导出用例
- **THEN** 消息内容、顺序与截取结果与变更前一致
