## Purpose

规定兼容插槽自行翻译并生成 v2 会话、Core 把生成结果当作正常会话加载，以及兼容插槽的子会话列表合并行为。

## ADDED Requirements

### Requirement: Compat translation returns only success or failure and the slot generates the v2 transcript

`TranscriptCompatibleBackend::transcript_translate` SHALL 只返回成功或失败：成功表示插槽已经把该历史会话翻译并生成主后端可正常加载的 v2 会话；失败返回错误。Core SHALL NOT 要求插槽返回完整翻译条目，也 SHALL NOT 在导入路径中逐条重放翻译结果。

翻译成功后，Core SHALL 通过主后端的正常定位重新确认该会话存在，登记选型并继续按正常会话读取；重新定位不到该会话时 SHALL 返回错误且不登记选型、不触发交接。翻译失败 SHALL 原样返回错误，不改变会话选型，下一次访问重新交给兼容插槽翻译。

#### Scenario: Slot-generated v2 session loads as a normal session

- **WHEN** 主后端不持有某会话，兼容插槽能承接它并完成翻译与 v2 会话生成
- **THEN** Core 调用一次插槽翻译，在主后端重新定位到该会话并按正常会话读取条目；之后的写入落在主后端，插槽不再被翻译

#### Scenario: Translation success without a resulting transcript is rejected

- **WHEN** 兼容插槽的翻译返回成功，但主后端重新定位不到该会话
- **THEN** 访问返回错误，不登记选型，不调用旧数据交接；之后修复后再次访问重新尝试翻译

#### Scenario: Translation failure is reported and retryable

- **WHEN** 兼容插槽翻译返回错误
- **THEN** 访问返回该错误且不登记选型；下一次访问再次调用插槽翻译，成功后再按主后端正常加载

### Requirement: Translation receives session data directory and environment

`TranscriptStoreBackend::translation_store_environment` SHALL 提供主后端的 `config_home` 与会话数据根目录 `session_data_dir`（缺省 `None`，由 Core 回退默认配置）。Core 调用 `transcript_translate` SHALL 传入 `session_data_dir` 与 `TranscriptTranslateEnvironment`（`config_home`、`app_version`、`platform`、`process_cwd`）。翻译 SHALL 记录开始、完成与失败日志（含 `session_id`、`backend_kind`、`duration_ms` 与错误分类），不记录本机绝对路径。

#### Scenario: Slot receives storage roots and runtime environment

- **WHEN** 主后端注册了存储环境并触发兼容会话翻译
- **THEN** 插槽收到的 `session_data_dir` 等于主后端会话数据根目录，环境包含配置根目录、当前应用版本与运行平台

### Requirement: Session existence is awaited before session operations

`session_exists` SHALL 在兼容会话翻译与主后端重新定位完成之后才返回结果；翻译进行中并发查询 SHALL 等待并复用同一次翻译，不得首次返回 `false`。翻译返回成功但主后端定位不到会话时 SHALL 返回错误而不是 `false`。

会话相关操作 SHALL 先做存在性检查；需要登记会话的操作在会话存在但尚未登记时 SHALL 先打开恢复。HTTP/插件入口同样 SHALL 先检查存在并按需打开。存在性检查失败 SHALL 返回对应不存在错误，不得绕过检查直接读写会话资源。

#### Scenario: First concurrent existence checks wait for translation

- **WHEN** 兼容会话翻译被延迟，两个 `session_exists` 查询并发到达
- **THEN** 两个查询都等待翻译完成并返回存在，插槽只被翻译一次

#### Scenario: Compat session operation triggers translation and opens the session

- **WHEN** 对只在兼容插槽里的会话直接执行消息追加等会话操作
- **THEN** 操作先完成存在性检查（触发翻译），打开恢复会话登记，再执行原操作

### Requirement: Compat slots contribute sub-sessions to list APIs

`TranscriptCompatibleBackend::list_sub_transcripts` SHALL 返回插槽持有的子代理会话摘要（含父会话），不支持子会话的插槽缺省返回空列表。Core 的 `list_sub_transcripts` SHALL 合并全部主候选后端与兼容插槽的结果：同一子会话 ID 以主后端为准，多个插槽按注册顺序先者优先；合并后按更新时间降序、会话 ID 升序排序，再按 `limit` 截断；任一插槽扫描失败 SHALL 整体报错。

`list_session_ids` SHALL 同时包含兼容插槽列出的主会话与子会话 ID。

#### Scenario: Compat-only sub-session is listed with its parent

- **WHEN** 兼容插槽列出一个主后端没有的子会话，会话层以 `withSubSession` 列出会话或查询该子会话
- **THEN** 结果包含该子会话且父会话 ID 来自插槽摘要

#### Scenario: Primary sub-session overrides compat summary

- **WHEN** 主后端与兼容插槽持有同一个子会话 ID
- **THEN** 列表只出现一次且采用主后端的摘要
