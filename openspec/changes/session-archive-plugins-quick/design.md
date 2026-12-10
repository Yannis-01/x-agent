# 会话归档、标签与状态栏组件详细设计

## Context

状态：`session-archive` 是全部方法报「未实现」的桩；`tag` 没有归属插件，`session.update` 对 `tag`、`time` 一律按字段不支持拒绝；`core-openapi::v2::session::SESSION_STATUSLINE` 已定义但无路由。依据是会话管理设计稿 `sr.session-archive.archive-and-filter`（AR-SA-01）、`sr.session-archive.delete-and-cleanup`（AR-SA-02～05）、`PATCH /session/:sessionID`（`tag`、`time.archived`）与 TUI 的 `/tags` 设计（校验常量）。阅读顺序：D1～D11 看行为口径，文件结构表看改动位置，Test Design 看测试期望值。

### 横切约定

策略: 自主设计
参考源: 会话管理设计稿的 AR-SA-01～05 与 `PATCH /session/:sessionID` 字段表；`/tags` 设计的校验常量（`TAG_MAX_LENGTH = 64` 码点、保留字 `archived` / `all` 小写比较、控制字符覆盖 C0/C1 + DEL、只剥首个 `^#+`）。

- 业务代码只改 `crates/core/plugins/context-management/session-management`、`crates/core/contracts/context-management-contracts` 与 `crates/core/bootstrap`；`session.update` 的分发是用户点名接入的接口，在 `crates/core/plugins/session-controller` 内只动 `api/session_update.rs`、会话 JSON 投影、依赖声明与测试。
- 元数据事实一律经 `SessionMetaApi` 写入：事实是转录里的 `MetadataChanged`，`session/updated` 由 session-meta 统一发布，新组件不自己推送公共事件。
- 插件只使用 `cordis-plugin-sdk`；业务调用用 `service_snapshot` / `get` 得到的句柄与 `call` / `call_async`。
- 日志只记会话 ID、字段名与错误分类，不记标签值、标题、命令或简报内容。
- 测试放在 crate 的 `tests/`：单元测试经源模块的 `#[cfg(test)] #[path]` 入口挂载，插件生命周期与 HTTP 用例挂进 `tests/plugin.rs`；黑盒用例放在 `crates/core/bootstrap/tests/`。
- 数值字面量带类型后缀；`usize` / `u64` 运算用 `saturating_*`；百分比用 `f64` 且先判窗口非零；生产代码不新增 `unwrap` / `expect`。
- 未实现的行为在函数内标 `TODO(<组件>): ...` 并写明阻塞原因，不返回伪造的成功结果。

### 知识路由

tags: [session, metadata, http, cordis]
routed_skills: []

本次不引入新依赖，也不涉及异步运行时或并发原语的新用法；会话内没有可路由的 `rust-*` 技能。PB-A / PB-C 不可用：依据本地源码与设计稿设计。

## Goals / Non-Goals

目标：标签有唯一归属且非法值在写入前被拒绝；归档与取消归档可用，列表默认过滤归档会话；删除按设计稿顺序编排并返回删除报告；`session.update` 的 `tag` 与 `time.archived` 有写入路径；`session.statusline` 有路由、从其他插件取数，并按配置执行状态栏命令；三个组件在 bootstrap 中挂载。

边界：不改 wire DTO 与 `core-openapi`；不改 session-meta 对普通写入的活跃会话门闩（离线写入是新增的显式入口，见 D10）；状态栏命令执行前不做工作区信任判断（见 D8，标 `TODO(session-statusline)`）；不实现删除的代次仲裁与超时强制推进；`metadata`、`permission` 字段仍按不支持拒绝。

## Decisions

### 文件结构

路径缩写仅用于本表：C=`crates/core/contracts/context-management-contracts`，S=`crates/core/plugins/context-management/session-management`，SC=`crates/core/plugins/session-controller`，B=`crates/core/bootstrap`。标「新」的文件为新增，其余为现有文件。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| C/src/session/session-meta-tag/{mod,api,types}.rs（新） | 标签常量与 `SessionMetaTagApi` | D1 | 1.2 |
| C/src/service/session-meta-tag/{mod,service}.rs（新） | `SessionMetaTagService` 槽 | D1 | 1.2 |
| C/src/session/mod.rs、C/src/session/service/mod.rs | 导出标签契约 | D1 | 1.2 |
| C/src/session/session-meta-title/api.rs | `wait_pending_title` 默认方法 | D5 | 1.6 |
| C/src/session/session-meta/api.rs | 离线写入的默认方法 `set_session_meta_detached` / `delete_session_meta_key_detached` | D10 | 2.2 |
| S/src/codeagent/session_meta_tag/{mod,session_meta_tag}.rs（新） | 校验、读写、归档通道、门控 | D1～D3 | 1.1、1.2 |
| S/src/plugin/codeagent/session_meta_tag.rs（新） | Cordis 适配与 waterfall 挂载 | D3 | 1.2 |
| S/src/codeagent/mod.rs、S/src/plugin/codeagent/mod.rs | 登记三个组件 | — | 1.2、1.6、1.8 |
| S/src/codeagent/session_meta/projection.rs | `ARCHIVE_PLUGIN` 公开给标签组件 | D3 | 1.2 |
| S/src/codeagent/session/queries.rs | 常量改引契约；`time.archived` 取值 | D4 | 1.6 |
| S/src/plugin/codeagent/session_view.rs、SC/src/api/session.rs | 投影 `time.archived` | D4 | 1.6 |
| S/src/codeagent/session_archive/{mod,session_archive}.rs | 归档、删除编排、过期清理 | D4～D6 | 1.5、1.6 |
| S/src/codeagent/session_archive/cleanup.rs（新） | 清理配置 `cleanupPeriodDays` 的声明与读取、定期触发 | D11 | 2.4 |
| S/src/plugin/codeagent/session_archive.rs | 服务发布与清理任务 | D6、D11 | 1.5、1.6、2.4 |
| S/src/plugin/codeagent/session_http.rs | `DELETE` 端点留在会话插件，经归档服务编排 | D6 | 2.1 |
| S/src/codeagent/session_meta/session_meta/{mod,read,write}.rs、session_gate.rs | 离线写入的提交链路与 `is_registered` | D10 | 2.2 |
| S/src/codeagent/session_meta_title/session_meta_title.rs | 等待在途标题生成；用户命名走离线写入 | D5、D10 | 1.6、2.3 |
| S/src/codeagent/session_statusline/{mod,session_statusline}.rs（新） | 状态简报组装与命令执行的编排 | D7、D8 | 1.7、1.8、3.2 |
| S/src/codeagent/session_statusline/settings.rs（新） | `statusLine` 配置项的声明与读取 | D8 | 3.2 |
| S/src/codeagent/session_statusline/command.rs（新） | 状态栏命令的执行：shell 选择、子进程规格、超时 | D8 | 3.2 |
| S/src/plugin/codeagent/{session_statusline,session_statusline_http}.rs（新） | v2 端点 | D8 | 1.8、3.2 |
| SC/src/api/session_update.rs、SC/src/plugin.rs | `tag` 与 `time.archived` 分发 | D2 | 1.3、1.4 |
| SC/tests/plugin.rs | 分发用例 | Test Design T8～T12 | 1.3、1.4 |
| B/src/service/runtime_plugins.rs | 挂载三个组件 | D9 | 1.10 |
| B/tests/session_archive_http.rs（新） | 真实回环 HTTP 黑盒 | Test Design T18～T20、T30 | 1.9、1.10、2.5 |
| S/build.rs、S/tests/storage_migrations.rs | 迁移脚本按包目录的相对路径嵌入；用例核对嵌入清单与迁移目录一致 | D12 | 2.10 |

### D1. 标签的唯一归属与校验

`tag` 是每会话至多一个值的单值字段，归属 `session-meta-tag`，键固定为 `("session-meta-tag", "tag")`。契约常量放在 `session-meta-tag::types`：字段名 `TAG_NAME`、保留字 `ARCHIVED_TAG = "archived"`、`RESERVED_TAG_VALUES = ["archived", "all"]`、`TAG_MAX_LENGTH = 64`；会话查询里的同名常量改为引用它们，避免两处字面量漂移。

`normalize_tag` 依次执行：剥掉开头的连续 `#`、去除首尾空白、拒绝含 C0/C1 控制字符或 DEL 的值、拒绝超过 64 个码点的值、拒绝小写比较后命中保留字的值。通过时返回规范化后的标签；去掉 `#` 与空白后为空时返回 `None`，设计稿的 `PATCH` 字段表规定「null/空串=移除」，所以 `set_tag` 把它当作移除标签。校验失败统一表示为 `TagViolation`，由 `set_tag` 转成 `MetaError::Rejected`，原因文本固定（见 Test Design T7）。

有效标签按会话查询的同一口径读取：`get_session_metas` 后按字段名展开。这样旧转录经投影得到的 `("session-archive", "tag")` 也能读到。

### D2. `session.update` 的分发

`session-controller` 的 `update` 在写入前解析全部服务，提交顺序为 `permission_mode` → `title` → `tag` → `time.archived`：

- `tag` 为 `Some(Some(值))` 时调用 `set_tag(id, Some(值))`，为 `Some(None)`（显式 `null`）时调用 `set_tag(id, None)` 移除标签；未携带时不处理。
- `time` 存在时交给归档通道：`archived` 有值即归档，缺省即取消归档（`{"time":{}}`）。显式 `archived: null` 到不了分发：wire 契约用 `present` 解析这个字段，显式 `null` 在解析请求体时就被拒绝（400）。
- 标签服务或归档服务缺席时返回 500 `tag service is unavailable` / `archive service is unavailable`；`Rejected` 映射 400 并带原因，`NotActive` 映射 400 `session is not active`，`InvalidSessionId` 映射 400，`NotFound` 映射 404，其余 500。
- `metadata` 与 `permission` 仍按 `session update field is not supported` 拒绝。

响应重新读取会话，因此 `tag` 与 `time.archived` 是写入后的实际值。

### D3. 保留字门控与旧槽位

`session-meta-tag` 用 `Listener::around` 订阅 `pre/session-meta-change`：写入方是本组件时放行；`source` 为删除或恢复回填时放行；其余写入只要字段名是 `tag`，就按 D1 校验新值，非法值短路为 `MetaChangeDecision::Reject`，规范化后为空的值同样拒绝（原因 `tag must not be empty`），因为其他写入方要移除标签应使用删除。因此其他插件无法绕过校验写入保留字，而归档通道可以在自己的键上写入 `archived`。

旧转录的 `tag` 条目被投影为 `("session-archive", "tag")`。标签组件每次写入或清除时，如果这个旧槽位存在，就对它追加墓碑，保证有效标签只由自己的键决定：写入自定义标签后旧值不再残留，清除后旧值不会重新出现。

归档通道 `set_archived(id, true)` 直接写入 `archived`；`set_archived(id, false)` 仅在有效标签是 `archived` 时清除，否则不做任何事。有效标签是 `archived` 时 `set_tag` 被拒绝，原因 `archived sessions cannot be tagged`：归档必须经 `time.archived` 通道，解除归档后才能改标签。

### D4. 归档状态在会话响应里的表达

`assemble` 在有效标签为 `archived` 时把转录摘要的 `updated_at`（epoch 毫秒）写进 `SessionTime.archived`，否则为 `None`。两处会话 JSON 投影在 `archived` 能解析为数字时输出 `time.archived`，不能解析或缺失时省略该键。列表过滤沿用现有实现：未指定 `includeArchived=true` 时剔除标签为 `archived` 的会话。

### D5. 删除前等待标题生成

`SessionMetaTitleApi` 新增带默认实现的 `wait_pending_title(session_id, timeout)`：默认不等待，供不生成标题的实现使用。`SessionMetaTitle` 用进程级 `Notify` 实现：生成凭证 `GenerationGuard` 释放时唤醒等待者；等待方先登记通知再检查在途集合，避免漏掉唤醒；超过 `timeout` 直接返回。它只等待，不取消也不触发生成。

### D6. 删除编排、端点归属与过期清理

`delete_session(id, timeout)` 的顺序：

1. 会话 ID 不是 UUID 形状时返回 `InvalidSessionId`，不触碰存储。
2. 会话不存在返回 `NotFound`。
3. 标题插件在场时等待在途的标题生成，等待上限取 `min(timeout, 5 s)`；标题插件缺席或超时都继续删除。
4. 调用 `SessionService::delete_session`：关闭会话、删除元数据行、经转录层删除屏障移除转录、发布 `session/next/deleted`。
5. 删除后读取会话，`NotFound` 即表示转录已移除，写入 `DeleteReport.transcript_removed`。

`DeleteReport.generation` 恒为 `0`、`unfinished_resources` 恒为空：会话代次没有查询接口，删除同步等到会话关闭完成，没有「超时后仍未收尾」的资源。这两项依赖目标态的代次仲裁与超时强制推进，标 `TODO(session-archive)`。

`DELETE /api/v{1,2}/session/{session_id}` 仍由 `session` 插件注册（会话端点不拆到别的插件）。删除前的编排属于 `session-archive`，而它反过来依赖 `SessionService`，会话插件不能把它声明成依赖，所以在请求时用根访问视图解析：归档服务在场时经 `delete_session` 删除（等待在途的标题生成），不在场时直接调用 `SessionService::delete_session`。两个路径的对外行为一致：成功返回 `true`，重复删除或会话不存在返回 404，ID 形状非法返回 400。

`cleanup_expired_sessions(older_than)` 列出全部会话（含归档），删除 `time.updated` 早于截止时刻的会话，返回清理数量与失败数量。定期触发见 D11。

### D10. 未在本进程打开的会话也可以改标签、归档与改名

标签、归档与用户命名面向列表里的全部会话，其中包括服务重启后尚未加载的会话和已经关闭的会话；为了写一个标签去打开会话会触发恢复链（状态恢复事件、SessionStart hooks、工作目录切换），副作用与写入无关。所以 session-meta 增加离线写入，普通写入的活跃会话门闩保持不变：

- `SessionMetaApi` 新增带默认实现的 `set_session_meta_detached` 与 `delete_session_meta_key_detached`，默认实现等同于普通写入；`SessionMeta` 覆盖为离线写入。普通 `set` / `remove` 仍只许活跃会话（关闭后返回 `NotActive`），依赖这一点的调用方不受影响。
- 准入：会话已登记且未在关闭时与普通写入完全相同（持有本代次的许可）；已登记但正在关闭时返回 `NotActive`，不追加事实；未登记时继续，不经门闩。
- 提交链路与普通写入一致：对齐投影 → `change.pre` → 追加 `MetadataChanged`。区别在提交之后：按转录重建整份投影并只写 projection-cache，不在内存里保留该会话的投影，结束时回收会话锁槽位。
- 一致性：重建总是在会话写锁内进行，并发的离线写入无论谁先落表，行都与转录一致；本次修订已不是最新时不重复发 `session/updated`。追加事实之后会话若在本进程被打开，交给普通路径按代次重建；转录里已找不到本次修订（会话被删除）时不落表。
- 删除安全：会话在本进程被删除后，转录层的删除屏障拒绝后续追加，离线写入不会让已删除的会话重新出现。调用方先确认会话存在（归档组件的 `ensure_exists`，`session.update` 的会话查询）。

`session-meta-tag` 的全部写入走离线入口；`session-meta-title` 的用户命名（`TitleSource::User`）走离线入口，自动生成仍走普通写入（它只发生在活跃会话的轮次里）。

### D11. 定期清理默认关闭，由配置显式开启

清理默认关闭，没有兜底的默认天数：只有配置里显式给出 `cleanupPeriodDays`（正整数，单位为天）才启用，删除修改时间早于 N 天的会话。没有配置这一项、配置为 `0`、负数或非整数都按关闭处理。

- 配置声明：归档插件在 `ConfigSchemaRegistry` 在场时声明整数类型的 `cleanupPeriodDays`（拥有者 `session-archive`，取值范围 0～36500）。注册表缺席或注册失败只记日志，不阻止插件激活。
- 读取：`cleanupPeriodDays` 是全局配置，清理也面向全部会话，所以经 `SettingsProvider` 按当前进程目录绑定读取，不绑定某个会话的工作区。配置服务缺席或读不出来时按关闭处理。读取入口是 `CleanupPeriodSource` 端口，生产实现是 `SettingsProvider` 的薄包装。
- 触发：归档插件在 `apply` 里启动属于本运行代次的任务，启动时先清理一次，之后每天一次；每次触发都重新读取配置，所以修改配置（包括改回 `0`）最迟在下一个周期生效。插件停止时任务随代次取消。错过的周期不补跑。
- 测试注入：插件配置 `SessionArchiveConfig::cleanup_interval` 可缩短周期，为零时取默认值（一天）。

### D12. 迁移脚本按包目录的相对路径嵌入

CI 的质量检查会用另一个检出跑基线，两个检出共用同一个 Cargo target 目录。`session-management` 的构建脚本原先把迁移文件的绝对路径写进生成文件；换到另一个检出后，缓存的生成文件会指向已经删除的目录，检查表因此报出 `couldn't read …/migrations`。生成文件改为按 `CARGO_MANIFEST_DIR` 解析的相对路径，嵌入的脚本内容不变。

这部分直接拣选 !254 的修复提交（`285bd302`），不另写一份：!254 先合入时，本变更变基后会自动去掉这个重复的提交。CI 让两个检出共用 target 目录的做法（`.ci/mr_metric.py` 的 `checkout_base`）不在本变更的范围内。

### D7. 状态简报的数据来源

`session-statusline` 不持有业务状态，按需向其他插件取数：

| 字段 | 来源 | 取不到时 |
|---|---|---|
| `model` | 模型选择器的会话当前模型，其次转录里保存的模型，再次初始模型；取 `model_id` | 缺省 |
| `permissionMode` | 权限插件发布的 `SessionPermissionModeQueryService` | 缺省 |
| `sessionName` | 会话查询的标题回退链 | 缺省 |
| `contextWindow` | 计量服务：`total_input_tokens` 取最近一次 API usage 的 `input + cache_creation + cache_read`，`total_output_tokens` 取 `output`；`get_effective_context_window_size` 给出 `context_window_size`；`get_token` 给出 `current_usage`（工具清单取自 `ToolCatalogService`，缺席时按空清单）；`used_percentage = current_usage × 100 / context_window_size`，`remaining_percentage = 100 - used_percentage`，窗口为 0 时两个百分比缺省 | 缺省 |
| `exceeds200kTokens` | 最近一次 API usage 的 `total_input_tokens + total_output_tokens` 超过 200000 | 缺省 |
| `cost`、`addedDirs` | 无服务提供 | 缺省，标 `TODO(session-statusline)` |
| `vimMode` | 只有 TUI 知道，取请求体 | 缺省 |

`model` 解析不出来时（没有模型选择器、转录与初始模型都没有）不查询计量服务：窗口与占用都依赖模型，这两个字段保持请求体的值。业务组件经窄接口 `StatuslineUsage` 读取用量，计量服务的适配 `MeterUsage` 把任何读取失败都当作取不到。

服务端取到的值优先；服务端没有来源的字段回退到请求体里客户端给出的值。会话不存在时返回 404，ID 形状非法返回 400。

### D8. 端点与命令执行

插件注册 `POST /api/v2/session/{session_id}/statusline`，路径、入参与响应取自 `core-openapi::v2::session::SESSION_STATUSLINE` 的定义。请求体按 `StatusLineRequest` 解析。组装好的简报由 `SessionStatusline::brief` 对进程内调用方开放。

**配置项由本插件注册。** 配置契约（`ConfigInfo` / `ConfigPatch`）里已经有 `statusLine` 的形状：`type`（固定为 `command`）、`command` 与可选的 `padding`，但运行时没有任何插件注册它，而配置服务不会返回未登记的字段。`session-statusline` 在 `ConfigSchemaRegistry` 在场时登记 `statusLine` 对象及其三个子字段，在 `SettingsProvider` 在场时按会话的工作目录绑定工作区读取生效配置，工作区绑定按目录缓存。读取口径：`type` 为 `command` 且 `command` 去掉首尾空白后非空才算配置了命令，其余取值（缺字段、类型不符、负数或非有限数的 `padding`）都按未配置处理，不报错。`padding` 是显示设置：响应契约没有对应字段，本组件只读取与校验，由客户端经配置接口读取后使用。

**执行。** 配置了命令且 `disableAllHooks` 不为 `true` 时，把简报序列化为 JSON 写进子进程的标准输入，经 `SubprocessExecutorService` 执行：

- shell：Unix 用 `bash -c <command>`；Windows 优先用本机可用的 bash（探测顺序与 hooks 一致：`git.exe` 相邻的 git-bash、常见安装目录、PATH，排除 WSL shim），没有可用的 bash 时回退 PowerShell。
- 工作目录是会话的工作目录；另外注入 `CODEAGENT3_PROJECT_DIR` 与 `CLAUDE_PROJECT_DIR`，其余环境变量由子进程执行器提供（已剔除敏感项）。
- 标准输出与标准错误各保留至多 64 KiB；命令超过 5 秒没有退出时终止进程，按失败处理。调用方放弃等待（请求被取消）或本插件退役时，这次调用启动的进程同样被终止。

退出码为 0 且没有超时、没有被截断时 `succeeded` 为 `true`，`output` 为去掉首尾空白后的标准输出；其余情况 `succeeded` 为 `false` 且省略 `output`。`command` 是实际启动过的命令字符串。没有启动命令时（未配置、已停用、没有子进程执行器、找不到可用的 shell）只返回 `{"succeeded": false}`。

**`disableAllHooks` 同时停用状态栏。** 配置契约对这一项的说明是「停用全部 hooks 与状态栏命令的执行」，所以它在生效配置里为 `true` 时不执行状态栏命令。这一项由 hook 域注册，本组件只读取。

**工作区信任判断尚未接入，标 `TODO(session-statusline)`。** hooks 在运行用户配置的命令之前会确认工作区受信任；这个判断目前没有面向本组件的入口。按当前决定，状态栏命令不等这个判断，直接执行。后果是：项目级 `.cac/settings.json` 里的 `statusLine` 也会在尚未受信任的工作区执行。解除条件：hook 域或权限域提供工作区信任的查询入口，本组件在执行前调用它，不支持的请求按未执行处理。

### D9. 装配顺序

`mount_context` 在标题组件之后依次挂载 `session-meta-tag` 与 `session-archive`：前者只依赖 session-meta，后者依赖会话服务与标签服务，并把标题服务、`ConfigSchemaRegistry` 与 `SettingsProvider` 声明为可选依赖。`session-statusline` 依赖会话服务，把权限模式查询服务与计量服务声明为可选依赖；Cordis 只在 `apply` 时解析一次可选依赖，所以它必须在权限插件与计量服务发布之后挂载，位置放在 `mount_context_llm_services` 之后。

## Test Design

期望值在写测试前锁定为字面量。T1～T3 的标签用例挂在真实插件栈上（transcript + JSONL 后端 + session-meta + session + session-meta-tag）。

| 编号 | 场景 | 输入 | 期望 |
|---|---|---|---|
| T1 | `normalize_tag` 边界 | `"foo"`、`"##foo"`、`"  foo  "` | `Ok("foo")` |
| T2 | `normalize_tag` 空值 | `""`、`"   "`、`"#"` | `Ok(None)`，表示移除 |
| T3 | `normalize_tag` 控制字符 | `"a\u{0007}b"`、`"a\u{009F}b"` | `Err(ControlCharacter)` |
| T4 | `normalize_tag` 长度 | 64 个 `中`、65 个 `a` | `Ok(64 字符)`、`Err(TooLong)` |
| T5 | `normalize_tag` 保留字 | `"archived"`、`"ARCHIVED"`、`"all"`、`"ALL"` | `Err(Reserved)` |
| T6 | 写入、读取、清除 | `set_tag("foo")` → `get_tag` → `set_tag(None)` → `get_tag` | `Some("foo")`、`None`；`get_session().tag` 同步变化 |
| T7 | 原因文本 | 依次用控制字符、65 字符、`"archived"` 调 `set_tag` | `Rejected` 的 `reason` 依次为 `tag must not contain control characters`、`tag must not exceed 64 characters`、`tag is reserved: archived` |
| T8 | 门控拦截其他写入方 | 以 `other` 为写入方直接 `set_session_meta(tag = "archived")` | `Err(Rejected)`，`reason` 为 `tag is reserved: archived` |
| T9 | 门控放行与拦截其他写入方的合法值 | 以 `other` 为写入方写 `tag = "foo"`，再写 `tag = ""` | 前者 `Ok` 且 `get_tag` 为 `Some("foo")`；后者 `Rejected`，`reason` 为 `tag must not be empty` |
| T10 | 归档通道 | `set_archived(true)` → `get_tag` → `set_archived(false)` → `get_tag` | `Some("archived")`、`None` |
| T11 | 归档会话不能改标签 | `set_archived(true)` 后 `set_tag("bar")` | `Err(Rejected)`，`reason` 为 `archived sessions cannot be tagged` |
| T12 | 旧槽位墓碑 | 直接写 `("session-archive", "tag") = "old"` → `get_tag` → `set_tag(None)` → `get_tag` | `Some("old")`、`None` |
| T13 | 列表过滤与归档时间 | `set_archived(true)` 后 `list_sessions`（缺省与 `include_archived = true`）、`get_session`；再 `set_archived(false)` 后 `get_session` | 缺省列表不含该会话，`include_archived` 含；归档时 `time.archived` 与 `time.updated` 相等，取消归档后 `archived` 为 `None` |
| T14 | `session.update` 的 `tag` | 请求体 `{"tag":"foo"}`、`{"tag":null}`，标签服务为记录调用的假件 | 状态 200；假件依次收到 `Some("foo")`、`None` |
| T15 | `session.update` 的标签错误 | 假件返回 `Rejected{reason}`、`NotActive` | 状态 400，`message` 为原因文本、`session is not active` |
| T16 | `session.update` 服务缺席 | 请求体 `{"tag":"foo"}`、`{"time":{"archived":1}}`，不挂载对应服务 | 状态 500 |
| T17 | `session.update` 的 `time.archived` | `{"time":{"archived":1}}`、`{"time":{}}`、`{"time":{"archived":null}}`，归档服务为假件 | 前两者状态 200，假件依次收到 `archived = true`、`false`；第三者被契约解析器拒绝，状态 400，假件没有收到第三次调用 |
| T18 | 黑盒：标签 | `PATCH {"tag":"feat"}` → `GET`；`PATCH {"tag":"archived"}` | 200 且 `tag == "feat"`；400 |
| T19 | 黑盒：归档 | `PATCH {"time":{"archived":1}}` → 列表（缺省与 `includeArchived=true`）→ `GET` → `PATCH {"time":{"archived":null}}` → 列表 | 200；缺省列表不含，`includeArchived` 含；`time.archived` 为数字；200 后列表重新含该会话 |
| T20 | 黑盒：状态栏与删除 | 用户设置里没有 `statusLine`；`POST /api/v2/session/{id}/statusline`，请求体 `{}`；`DELETE` → `GET` | 200 且 `succeeded == false`；200 `true` 后 `GET` 为 404 |
| T21 | 等待标题生成 | 无在途生成；在途生成在 100 ms 后释放；在途生成一直持有且 `timeout = 50 ms` | 立即返回（耗时 < 200 ms）；释放后返回（耗时 ≥ 80 ms）；约 50 ms 后返回（耗时 ≥ 40 ms） |
| T22 | 归档服务错误 | 形状非法的 ID、不存在的 ID 调 `archive_session` 与 `delete_session` | 依次为 `InvalidSessionId`、`NotFound` |
| T23 | 删除报告 | 删除已存在的会话后再删一次 | `transcript_removed == true`、`generation == 0`、`unfinished_resources` 为空；再删为 `NotFound` |
| T24 | 端点归属 | 分别在挂载与不挂载归档插件时启动 | 会话插件注册列出、查询、消息、删除各两个版本；归档插件不注册端点；不挂载归档插件时 `DELETE` 同样删除成功 |
| T25 | 状态栏路由 | 挂载状态栏组件 | 只注册 `POST /api/v2/session/{session_id}/statusline`，v1 没有 |
| T26 | 状态栏错误 | 不存在的会话、形状非法的 ID | 404、400 |
| T27 | 简报取数 | 标题为 `T` 的会话，权限查询假件返回 `plan`，选模假件解析到 `main`，用量假件给出最近用量 `input 100 / output 20 / cache_read 30`、当前占用 `150`、窗口 `1000`，请求体 `{"vimMode":"NORMAL","model":"client-model"}` | `session_name == Some("T")`、`permission_mode == Some("plan")`、`model == Some("main")`、`vim_mode == Some("NORMAL")`；`context_window` 的 `total_input_tokens 130`、`total_output_tokens 20`、`context_window_size 1000`、`current_usage 150`、`used_percentage 15`、`remaining_percentage 85`；`exceeds200k_tokens == Some(false)`；`cost`、`added_dirs` 为 `None` |
| T27b | 简报没有来源 | 没有选模、计量与权限来源，请求体 `{"model":"client-model","permissionMode":"default"}` | `model`、`permission_mode` 保持请求体的值，`context_window`、`exceeds200k_tokens` 为 `None` |
| T27c | 简报的阈值与零窗口 | 最近用量 `input 200000 / output 1`，窗口 `0` | `exceeds200k_tokens == Some(true)`；`used_percentage`、`remaining_percentage` 为 `None` |
| T27d | 状态栏请求体 | `{"colour":"red"}` | 400：契约不接受未知字段 |
| T28 | 离线写入 | 只登记转录、不登记活跃会话，调 `set_detached` | 事实进入转录，投影行落表；新的 `SessionMeta` 实例读到新值；内存里没有该会话的投影，锁槽位已回收；对外发布一次 `session/updated` |
| T29 | 普通写入仍然要求活跃登记 | 同上，调普通 `set`；对正在关闭的会话调 `set_detached` | 都返回 `NotActive`，不追加事实 |
| T30 | 黑盒：重启后的会话 | 第一个进程创建会话并停止；第二个进程对它 `PATCH {"title","tag"}`、归档、`DELETE` | 200 且响应带新的标题与标签；默认列表不再包含它；`DELETE` 为 200，之后 `GET` 为 404 |
| T31 | 清理默认关闭 | 配置里没有 `cleanupPeriodDays`；配置为 `0` | 等过多个周期后过期会话仍然存在 |
| T32 | 配置开启清理 | `cleanupPeriodDays = 1`，一个会话的修改时间很早，另一个刚刚修改 | 第一个会话在首次触发时被删除，第二个保留；注册表收到拥有者为 `session-archive` 的整数声明 |
| T33 | 配置变更与停止 | 清理过程中把配置改为 `0` 再改回 `1`；停止归档插件 | 改为 `0` 后过期会话保留，改回 `1` 后下一个周期被删除；插件停止后不再清理 |
| T34 | 状态栏配置项的声明 | 状态栏插件在场，读取配置注册表 | 收到拥有者为 `session-statusline` 的声明：`statusLine` 为对象，子字段 `type`（字符串，必填）、`command`（字符串，必填）、`padding`（数字） |
| T35 | 状态栏配置的解析 | `{"type":"command","command":"echo hi","padding":2}`；`{"type":"other","command":"x"}`；`{"type":"command","command":"   "}`；`disableAllHooks = true` | 依次解析出命令 `echo hi` 与 `padding = 2`；后两者视为未配置；`disableAllHooks` 为真时停用 |
| T36 | 配置了命令 | 用户设置 `statusLine.command = "printf hi"`，子进程假件返回标准输出 `"  hi\n"`、退出码 0，请求体 `{"sessionName":"client"}`、会话标题为 `T` | 200，正文 `{"output":"hi","succeeded":true,"command":"printf hi"}`；假件收到的标准输入解析后 `session_name == Some("T")`，工作目录是会话的工作目录，Unix 下程序解析自 `bash`、参数为 `["-c","printf hi"]` |
| T37 | 命令失败与未执行 | 假件返回退出码 1；`disableAllHooks = true`；没有子进程执行器 | 依次为 `{"succeeded":false,"command":"printf hi"}`、`{"succeeded":false}`、`{"succeeded":false}`；后两种情况假件没有收到调用 |
| T38 | 黑盒：配置了命令 | 用户设置 `statusLine.command = "echo ok"`，`POST /api/v2/session/{id}/statusline`，请求体 `{}` | 200，`output == "ok"`、`succeeded == true`、`command == "echo ok"` |
| T39 | 命令超时 | 子进程假件启动的进程一直不退出，执行器的时限设为 50 ms | 约 50 ms 后返回，结果 `timed_out == true`，进程被终止；响应为 `{"succeeded":false,"command":"sleep 10"}` |
| T40 | 调用方放弃等待 | 子进程假件启动的进程一直不退出，丢弃执行调用的 future | 这次调用启动的进程被取消：取消令牌被触发，并另行发起终止 |
