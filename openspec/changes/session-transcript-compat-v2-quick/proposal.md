## Why

兼容插槽目前把历史会话翻译成完整条目序列交回转录层，由 Core 逐条重放写入主后端。这要求兼容插件和 Core 共同理解写入顺序、幂等键与半成品状态，也让插槽无法自己生成符合当前格式的 v2 会话；同时兼容插槽只支持主会话列表，子代理会话无法被列表发现。

## What Changes

- **翻译接口只返回成功/失败**：`TranscriptCompatibleBackend::transcript_translate` 改为返回成功或失败；兼容插件负责把历史会话翻译并生成主后端可直接加载的 v2 会话。成功后 Core 把该会话当作正常会话，从主后端重新定位并加载。
- **删除 Core 重放导入**：不再由 Core 调用 `create_transcripts` / `append_entry` 重放翻译结果，也不再维护导入未完成标记；翻译失败原样报错，下一次访问重新调用插槽翻译。
- **兼容插槽支持子会话列表**：契约新增 `list_sub_transcripts`（缺省返回空列表），Core 的 `list_sub_transcripts` 与 `list_session_ids` 合并插槽提供的子代理会话，主后端优先；会话层的 `withSubSession` 列表与子会话查询因此能看到兼容插槽里的子会话。
- **保持既有生命周期**：注册去重、旧数据交接、删除与反向定位行为不变，交接仍发生在翻译成功并重新定位到主后端之后。
- **翻译环境契约**：主后端向转录层提供配置根目录与会话数据根目录；`transcript_translate` 接收 `session_data_dir` 与运行环境（配置根目录、写入端版本、平台、进程当前目录），不再由插槽猜测落点。
- **统一存在性前置检查**：`session_exists` 等待兼容翻译完成后才回答；所有会话相关操作先做存在性检查（需要登记会话的操作再打开恢复），覆盖会话服务、HTTP/插件入口与转录定位；翻译过程记录开始/完成/失败日志与耗时。

## Capabilities

### New Capabilities

- `session-transcript-compat-v2`：兼容插槽自产 v2 会话，Core 按正常会话加载并合并其子会话列表。

### Modified Capabilities

无。

## Impact

- **契约仓**：修改 `CodeAgentContracts` 的 `TranscriptCompatibleBackend`，调整 `transcript_translate` 签名、新增 `list_sub_transcripts` 缺省实现，并移除不再使用的 `TranslatedTranscript`。
- **Core**：修改 `session-management` 的转录兼容插槽模块与路由、列表合并逻辑；更新兼容插槽测试支持与集成测试。
- **行为变化**：只在兼容插槽里的会话首次被访问时由插槽生成 v2 会话，Core 随后按正常会话读取；兼容插槽不实现子会话列表或未返回子会话时行为与旧版一致；Core 自身的条目重放与断点续传机制移除，完整性/幂等由插槽负责。
