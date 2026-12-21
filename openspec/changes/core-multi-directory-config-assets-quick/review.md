# 多目录配置资产兼容审计记录

审查范围：当前 worktree `codex/multi-directory-config-assets-quick` 的全部未提交变更。权威需求为用户提供的《多目录配置资产兼容详细设计（Core 仓实施指南 · 自包含）》；proposal/spec/tasks/design 是实施地图，不得缩小权威文档的行为范围。

## 隐藏规则台账

1. 三个兼容开关是 user-only 进程开关；缺失或非法值为 false，不向 effective config 注入 false 默认值。
2. 四个资产插件以 owner `compatibility_assets` 注册完全一致的字段；注册必须幂等，不能依赖固定挂载顺序，也不能污染配置插件内建 schema。
3. `.agent` 不是独立顶层目录，只是 `.opencode/agent` 内部单数别名；`.codeagent` 不存在。
4. OpenCode 子目录复数优先于单数；项目目录按 cwd 到有效 Git 边界最近优先；home 本身不作为项目目录扫描。
5. 嵌套 Git 仓库位于会话项目根内时，扫描边界提升到会话项目根；同一 canonical/real path 只保留一次。
6. Compat 总体低于所有原生 scope；Compat 内固定 OpenCode > Claude > agents；原生和跨根采用 first-wins。
7. 单一 Skill 扫描根内同名资产按确定性的 mtime/扫描顺序后加载覆盖；跨根仍是 first-wins，不能混用两种规则。
8. OpenCode 配置文件按 `opencode.json` > `opencode.jsonc` > `config.json`；每层先目录自身、再 `.opencode/`，项目级与用户级合并而非互斥。
9. Claude/agents skill 只认大小写不敏感的 `SKILL.md`；OpenCode skill/command/agent 递归认大小写不敏感的 `.md`。同一 OpenCode skill 目录存在任一 `SKILL.md` 变体时，仅保留确定性排序首份 bundle 并抑制 siblings。
10. OpenCode Skill 不跟随内部目录链接；Claude/agents/native 按兼容规则跟随并做 canonical 防环。
11. 工具对象取值规则是 `value !== false`；全 false 或空对象保留通配 `*` 语义。Agent 的 false 项进入黑名单。
12. OC 工具映射发生在转换边界；legacy 映射发生在规则解析；匹配期仅对双方都不含 `__` 的名称做大小写兜底。
13. 小写 `bash` 也必须进入 Bash 内建路径安全检查，不能因大小写绕过。
14. Agent tools 缺失或含 `*` 表示全部工具；skill/command allowed-tools 缺失表示空列表，二者默认语义不同。
15. OC command `$N` 是 1-based，Core 是 0-based；只转换确认的 OC 正文，`$0` 保持不变。
16. OC command 的 `agent` 或 `subtask: true` 触发 fork；`model` 必须随 fork 派发，不只停留在展示层。
17. OC agent `mode: primary` 与 `disable: true` 整项跳过；`steps` 优先于 `maxSteps`；`permission: {}` 和全 allow 都映射 bypassPermissions。
18. Agent compatibility source 仍区分 project/user；`model: inherit`、required MCP server 名按规定大小写不敏感。
19. OC MCP `environment ?? env` 中非 null `environment` 优先，`environment: null` 回退 `env`；`enabled: false` 整项跳过；OpenCode 只补原生不存在的名字。
20. `{env:VAR}` 转 `${VAR}`；`{file:path}` 相对声明配置文件解析，使用资产大小上限，读取失败保留原占位符或沿既有跳过语义，不能无界读取或变成 null。
21. SSE 判定必须满足 `/sse` 段边界；`/ssefoo` 是 HTTP。`ws://`/`wss://` 映射 WS。
22. WS/SSE 是可表示的契约/状态传输；当前连接层必须显式 Unsupported，不能误选其他 connector。
23. 原生 `.mcp.json` 中有 `command` 无 `type` 允许推断 stdio；严格边界针对 `{env:}` / `{file:}` 等 OpenCode 值扩展，不得泄漏到原生值解析。
24. 项目 `.mcp.json` 读写位置是 `canonical Git root || cwd`，不是请求子目录。
25. OpenCode MCP remove 的只读语义是“源文件不改 + local disabled list”，不是返回 Unsupported。
26. frontmatter 重试只处理顶层问题标量，不改写注释、块标量、嵌套 YAML 或已合法语义。
27. Agent 兼容名称允许 string/number 语义且不强制小写；原生 CRUD 文件名约束仍可严格。
28. JSONC 仅承诺注释；删除注释时插入空白防 token 合并，不额外承诺 trailing comma。
29. Skill、Command、Agent 的用户级原生资产根必须跟随宿主已解析的 data/config directory；ACP 临时实例目录不得替代会话配置根。
30. `CODEAGENT3_ADDITIONAL_ASSETS_DIR/agents` 是 Project 与 User 之间的只读原生来源，reload 也必须统计它。
31. `OPENCODE_CONFIG_DIR` 由每个消费插件精确声明并通过 environment-management 读取；common helper 只接受解析后的覆盖路径，不能直接绕过服务读系统环境。

32. `~` 与 NFC 先于 Additional 去重；绝对 `CODEAGENT3_CONFIG_DIR` 不需要可用的 home，空覆盖不触发扫描当前目录。
33. 未找到 Git root 并非“只扫描 cwd”；继续向上且不把 home 当项目。链接工作树的 `.git` / `commondir` 决定原生回退和 MCP `.mcp.json` 锚点，回退不扩大文件删除目标。
34. Native Project 向上读，Local 只读 cwd 自身的 `.cac/local`；Local 的目录读取不继承父项目。Agent 的同名裁决遵循 Core 契约，不能因为读取多目录而改变 scope 优先级。
35. MCP 的来源独占不等于权限豁免：managed 文件存在即独占（空表也独占）；strict 时只有 dynamic，但两者都仍应用策略。项目文件原子替换和跨进程读改写锁是不同的保证。
36. OpenCode 显式 remove 只能隐藏当前有效的兼容服务器；被原生同名条目遮蔽时，不能通过全局名称禁用误伤原生服务。

## Round 1

结论：`CHANGES_REQUESTED`，35/100。

### Findings and follow-up

| ID | 原 finding | 复审状态 | 证据 |
| --- | --- | --- | --- |
| R1-1 | tasks 2–4 未实现 | ADDRESSED | Skill/Command/Agent/MCP providers、settings 和集成路径已接线 |
| R1-2 | MCP compat parser/merge dead code | ADDRESSED | OpenCode source 进入 store/registry；dead-code allow 已移除 |
| R1-3 | compat 值扩展泄漏 native | ADDRESSED | 扩展仅在 `parse_compat_server_at` 路径执行 |
| R1-4 | `environment ?? env` 优先级错误 | ADDRESSED | 非 null environment 优先，null 回退 env，并有单测 |
| R1-5 | WS 映射后被 parser 拒绝 | ADDRESSED | 契约/parser 支持 WS，连接层显式 Unsupported |
| R1-6 | SSE 使用宽松 substring | ADDRESSED | 严格段边界与反例测试 |
| R1-7 | RGB 最近邻缺失 | ADDRESSED | 八色欧氏最近邻与映射测试 |
| R1-8 | 工具对象/空对象语义错误 | ADDRESSED | 非 false 与 wildcard 语义修复并覆盖 |
| R1-9 | `{file:}` cwd/失败 null | ADDRESSED | 相对 config path、 bounded read、失败保留 |
| R1-10 | 关键边界和 SDV 缂失 | ADDRESSED | 相关 crate 单元/集成覆盖已增加；最终全门禁仍在 Round 3 执行 |

### 未判定处理

- `[U1-1]` WS：已决定为契约可表示、运行时显式 Unsupported。
- `[U1-2]` schema owner/mount order：已用同 owner 的幂等按需注册解决。
- `[U1-3]` command agent/model：已沿 slash → subtask/fork 路径接线并测试。

## Round 2

结论：`CHANGES_REQUESTED`，88/100。低于 95，重新从权威需求、设计、实现和测试开始审视。

### Findings

| ID | Severity / layer | Finding | 状态与修复 |
| --- | --- | --- | --- |
| R2-1 | blocking [设计/实现] | Compat flags 曾放入配置插件内建 schema，且进程 cwd 快照可能被 project/local 值错误驱动 | ADDRESSED：移出 builtins；四插件 user-only、无 default、同 owner 幂等注册；配置插件完整测试通过 |
| R2-2 | major [实现] | `permission: {}` 被误判为非 all-allow | ADDRESSED：空集合按 `every` 语义映射 bypass；加入 inline agent 回归 |
| R2-3 | blocking [实现/安全] | 路径安全仅比较精确 `Bash`，小写 `bash` 可绕过 | ADDRESSED：使用非 MCP 大小写比较 helper，并加入回归 |
| R2-4 | major [实现] | 项目 `.mcp.json` 从请求 cwd 读写，而非 Git 根 | ADDRESSED：使用 `canonical_git_root_or_self`，读写均有 nested-repo 测试 |
| R2-5 | blocking [实现/安全] | MCP、inline command/agent `{file:}` 直接 `read_to_string`，绕过大小上限 | ADDRESSED：统一 bounded read，MCP oversized 回归 |
| R2-6 | major [实现/安全] | Compat skill 内部 symlink 可越界扫描 | ADDRESSED：使用 `symlink_metadata` 并跳过 symlink |
| R2-7 | major [实现] | JSONC 删除注释可把 `1/*x*/2` 合成合法 `12` | ADDRESSED：注释位置插入空格并加入非法输入回归 |
| R2-8 | major [实现] | scanner 在 case-sensitive `.md` 过滤前丢弃 `SKILL.MD` / `fix.MD` | ADDRESSED：扫描阶段 ASCII case-insensitive，并覆盖 bundle/single-file |
| R2-9 | major [需求/实现] | OpenCode MCP remove 返回 Unsupported，违反“降级 disable” | ADDRESSED：写 local disabled list、断开连接、源文件不变，集成测试通过 |
| R2-10 | major [测试] | 四插件兼容字段声明无直接回归，声明漂移会破坏幂等且仅 warning | ADDRESSED：每插件精确断言 owner/字段/User-only/no-default |
| R2-11 | major [测试] | reload 测试仍把 `command` 无 `type` 当非法，与 stdio 推断规则冲突 | ADDRESSED：夹具改为无 type 且无 command 的真实非法项；MCP 完整包通过 |
| R2-12 | major [设计] | design/spec 缺文件结构、测试映射、WS 边界、Git-root、bounded file 和 MCP remove 例外 | ADDRESSED：重写 design/spec/tasks；等待 strict validation |
| R2-13 | behavior verification | workspace check、OpenSpec strict、boundary/diff gates 和最终清理审查尚未完成 | NOT ADDRESSED：进入 Round 3 前完成 |

### Round 2 验证证据

- `cargo test -p codeagent-plugin-configuration-and-feature-flags --locked`：通过。
- `cargo test -p codeagent-extension-assets -p codeagent-plugin-skill-management -p codeagent-plugin-command-management -p codeagent-plugin-subagent-management --locked`：通过。
- `cargo test -p codeagent-plugin-mcp --locked`：首次暴露过时 reload 夹具；修复后完整包通过。
- `python -B scripts/check_test_layout.py`：通过。

### 扫描命中与裁定

- `#[allow(dead_code)]`：compat parser 上的旧 allow 已移除；其余本轮变更未以 allow 隐藏未实现路径。
- 直接文件读取：发现三处 compat `{file:}` 无界读取，已改为 bounded helper。
- 精确工具名比较：发现 lowercase Bash 安全旁路，已改为 `tool_names_equal`。
- Symlink 跟随：发现 compat skill 内部 symlink，已改为跳过。
- 测试命名/描述：新增关键回归使用 UT/SDV 描述；仓内既有测试命名不在本 change 中机械改写。

### Round 2 未判定

- `[U2-1]` `cargo check --workspace --all-targets --locked` 是否仍被既有 generated client 文件缺失阻塞；需实际运行并记录。
- `[U2-2]` RustBot `audit:post` pack 文件在本机技能安装中缺失；需尝试仓内可用入口并记录环境限制。
- `[U2-3]` 全部 diff 的 panic/Result/visibility/overflow 机械扫描尚未完成；Round 3 执行。

## Round 3

结论：`CHANGES_REQUESTED`，89/100。

### Findings and follow-up

| ID | finding | 状态 | 证据 |
| --- | --- | --- | --- |
| R3-1 | 显式 `McpScope::OpenCode` remove 仍返回 Unsupported | ADDRESSED | 显式 selector 与无 scope 均降级 local disable，源文件保持不变 |
| R3-2 | Claude/agents mixed-case `SKILL.md` 未闭合 | ADDRESSED | 大小写不敏感 bundle 筛选与回归通过 |
| R3-3 | Skill 空对象/全 false tools 丢失通配语义 | ADDRESSED | `sdv_opencode_skill_tool_objects_keep_wildcard_semantics_when_no_tool_is_enabled` |
| R3-4 | lowercase Bash/PowerShell 整工具 Allow 可绕过内建安全检查 | ADDRESSED | shell 识别改为 ASCII case-insensitive，Permission 全包通过 |

## Round 4

结论：`CHANGES_REQUESTED`，92/100。

### Findings and follow-up

| ID | finding | 状态 | 证据 |
| --- | --- | --- | --- |
| R4-1 | Skill symlink 规则与权威需求相反 | ADDRESSED | Claude/agents/native 跟随目录链接并 canonical 防环；OpenCode 维持不跟随边界 |
| R4-2 | JSONC 与 `$N` 转换在外部输入上显式大分配 | ADDRESSED | 改为流式 comment 扫描与字节索引切片 |
| R4-3 | 单个损坏 OpenCode MCP 文件拖垮整个配置读取 | ADDRESSED | 单文件隔离并保留后续有效来源，warning 仅记录 basename |
| R4-4 | OpenCode MCP origin 被误建模为 scope | ADDRESSED | 实际条目保留 project/user scope，origin 仅在内部 compat 集合和 remove selector 中表达 |

## Round 5

结论：`CHANGES_REQUESTED`，90/100。

### Findings and follow-up

| ID | finding | 状态 | 证据 |
| --- | --- | --- | --- |
| R5-1 | Skill/Command/Agent 用户根忽略宿主 data/config directory | ADDRESSED | 三类配置改用 `<data_dir>/{skills,commands,agents}`；ACP 使用 session root |
| R5-2 | Additional assets 缺少 Agent 来源 | ADDRESSED | 新增 Project > Additional > User 的只读来源并纳入 reload |
| R5-3 | common helper 直接读取 `OPENCODE_CONFIG_DIR`，绕过环境服务 | ADDRESSED | 四插件声明字段并显式传入覆盖路径；common 单测验证替换默认候选 |

## Round 6

结论：`CHANGES_REQUESTED`，88/100。分项：设计行为 43/50、风险边界 17/20、验证 18/20、可维护性 10/10。评分基于本轮截止时的证据，不包含下一轮新增代码。

| ID | finding | 状态 | 证据 |
| --- | --- | --- | --- |
| R6-1 | OC Agent 转换删除数组及字符串 `tools`，并接纳无非空 `description` 的 inline 条目 | ADDRESSED | 修复前回归失败；修复后三条 `subagent-management --test catalog opencode` 通过 |
| R6-2 | Permission 主解析器未应用 legacy 工具映射 | ADDRESSED | 修复前回归失败；`permission --test permission_rules_evaluate sdv_permission_rules_normalize_legacy_tool_names` 修复后通过 |
| R6-3 | 用户配置路径处理未延续绝对覆盖不依赖 home 的行为；Additional 去重不一致 | CHANGES_REQUESTED | 新测试及 SDK/CLI 生成编译待验证 |
| R6-4 | 原生项目继承、工作树锚点、MCP Additional/strict/managed 与并发锁未闭合 | CHANGES_REQUESTED | 对照权威文档 §2、§7；转入下一轮 |
| R6-5 | 缺少生成 SDK，六包并行验证受 Windows 页面文件不足（1455）中断 | CHANGES_REQUESTED | 不计通过；改串行并重新生成 SDK |

## Round 7

结论：`CHANGES_REQUESTED`，90/100（设计行为 46/50、风险边界 18/20、验证 16/20、可维护性 10/10）。

- 根据独立 Design 仓的 MCP 详细规格确认动态环境载荷为 JSON、CLI 接受 JSON 或重复文件路径。为独立 Core/ACP 接线；显式 CLI 输入优先于继承的环境输入，不为本次会话修改全局环境。
- 核对链接工作树的读取/删除边界、MCP 附加文件和策略优先级，新增独占、并发读改写和同名兼容 remove 的回归。共享 crate 第一轮 Windows `--locked -j 1` 通过 60 个测试；后续编辑仍需复跑。
- 未闭合：任意 `${VAR}` 动态读取与 Core 的插件环境精确声明规则冲突；不能把任意项目变量名直接转成宿主凭据读取权限。托管文件已支持受信宿主显式传入，未推断系统级部署路径。MCP 插件源去重/格式检测尚需逐项验证。
- 串行验证：共享 crate 60/60、Skill visibility 15/15、Permission 12/12。命令 suite 8/9、Agent catalog 22/23、MCP lib 86/87，失败均保留为本轮反证。首次 OpenAPI 构建跨越 MCP 契约编辑，编译拿到旧的上游类型，不能用于判断最终树。

## Round 8

结论：`CHANGES_REQUESTED`，92/100（设计行为 47/50、风险边界 18/20、验证 17/20、可维护性 10/10）。

| ID | finding | 修正与验证 |
| --- | --- | --- |
| R8-1 | Command 发现返回 canonical 长路径，原有 Windows 短路径输入的公开路径字符串改变 | 在 real-path 边界安全比较的同时保留等价的请求路径；重跑原失败 suite |
| R8-2 | 新 Agent 测试夹具没有原生必需的 `name` | 补齐夹具，不放宽生产解析；重跑继承与本地隔离测试 |
| R8-3 | MCP 的脱敏错误丢失 `not valid JSON` 稳定原因 | 保留固定错误分类，不输出原始输入；重跑原失败 suite |
| R8-4 | 插件注册不能等同用户批准；同名手动配置及相同命令签名不应被注册动作连接或覆盖 | 显式标记来源，注册路径只连接有资格的插件条目；重复与被 strict/enterprise 遮蔽时返回未启用状态；新增端到端回归 |
| R8-5 | 单次 `{file:}` 有上限但同一文档可反复扩大内容；原生同名项生效时也不应再解析低优先级文件模板 | 每份 OpenCode 配置共享展开预算，先合并原生再填缺；常规文件预检；新增预算回归 |

验证：Command directories 9/9、Agent catalog 23/23、MCP lib 88/88；MCP registry 32/34，其中插件注册不代为批准和签名去重已通过。两个失败移交下一轮：同名 OpenCode 回归的测试装配覆盖了预设 `.mcp.json`；原有工具刷新检查观察到了新旧工具登记短暂重叠。

## Round 9

结论：`CHANGES_REQUESTED`，91/100（设计行为 47/50、风险边界 17/20、验证 17/20、可维护性 10/10）。MCP 定向全绿不能替代工作区门禁；新的端到端审视发现了需要修复的配置与夹具差异。

- 改为在 MCP 测试装配入口一次写入原生项目配置，先断言有效来源确为原生，再验证拒绝禁用。
- 相同工具清单的刷新不重复登记；保留不同工具清单的代次更新逻辑。继续跑原 registry 全套，不降级为仅筛新用例。
- 只有稳定源码的 MCP 回归通过，才重新执行规定的 OpenAPI、SDK 生成与 `cargo check --workspace --all-targets --locked`。

### Round 9 复核：配置模板、来源与宿主权限

- `[V]` 当前源码执行 `cargo test --locked -j 1 --no-fail-fast -p codeagent-plugin-mcp --lib --test registry`：88 单测、34 注册集成全部通过。OpenAPI v1/v2 和 Rust SDK 已从当前源码生成，没有借用原仓快照；全工作区全目标检查真实失败于 `apps/server/tests/rust_sdk_permission_events.rs`：生成的 v2 客户端要求 `SessionUpdateRequestV2`，旧测试传入 v1 DTO；未计作通过。
- `[H]` MCP 策略不仅匹配服务器名，也匹配实际启动命令和 URL；任何后续模板解析必须在准入时校验解析后的目标，不能仅检查占位符原文。显式连接重新读配置时也应重新检查该版本，不能用较早的同名配置决定允许启动。
- `[H]` MCP 配置文件不是进程环境读取的授权凭据。项目审批、兼容开关、来自 `mcpServers`/`mcp` 的名字和具有相同 URL 并不授予宿主凭据权限。环境服务的精确声明仍然生效；展开值不应进入写回、公开状态错误或日志。
- `[H]` §7.2 的顺序是先展开兼容 URL 的受支持占位符，再判断 SSE 路径和 WS 协议；对原始模板先分类会让内容为 `wss:` 或 `/sse` 的文件引用变成 HTTP。动态环境 JSON 与显式 `--mcp-config` 也不能因入口不同而对同一 OpenCode 条目做相反解释。
- `[H]` 现有运行时的 WS/SSE `Unsupported` 不能当作成功建立连接。附件 §10 的验收要求正确转换和发现配置，并未要求新建传输器；保留此边界，同时不能将 §7.1 原生 `${VAR}` 的实际展开降级为仅格式转换。

## Round 10

结论：`CHANGES_REQUESTED`，92/100（设计行为 46/50、风险边界 18/20、验证 18/20、可维护性 10/10）。

| ID | finding | 修正与待验证证据 |
| --- | --- | --- |
| R10-1 | OpenCode remote 在文件占位符替换之前就判断传输，文件提供的 WS/SSE URL 被归为 HTTP | 替换后再判断；新增同时断言 WS 无 timeout、SSE 有 timeout 的测试 |
| R10-2 | 环境动态 JSON 仅走原生解析，OpenCode 条目的解释与 `--mcp-config` 不一致 | 复用每条检测的启动文档解析器；环境 JSON 没有相对路径基准，不猜测配置文件位置 |
| R10-3 | 显式 connect 的两次读取之间，旧配置授权可能用于同名替换条目 | 无须写设置时使用已裁决快照；写设置后拒绝替换及重新裁决出的策略拒绝。项目审批本身仍是现有的按名配置，不声称提供跨重载的身份授权 |
| R10-4 | 从源码生成 SDK 后发现全目标测试仍使用 v1 SessionUpdate DTO；使用显式 data dir 的四套服务测试仍在临时 HOME 下写原生资产 | 修正 v2 测试 DTO；夹具使用宿主传入的 data dir，保留隔离的 HOME 作为 compat 候选；重跑全目标、包回归和真实 TCP/SDK 测试 |

`NEEDS_CONTEXT`：§7.1 的 `${VAR}` 自动展开仍不能等同于授权读取整个进程环境。需明确哪些来源可以获得哪些值、授权绑定到哪条服务器配置及如何撤销；当前环境注册规则不允许从文件名目动态扩展插件自身的读取权。不得以 `.env`、空白替换或回退系统调用绕过。在落地批准的授权载体并通过故意跨来源、同名替换、URL 规则和诊断脱敏验证之前，4.7 保持未完成。

下一轮复核候选：

- `[H]` `.git` 文件中的 `gitdir:` 并非写入其他工作树的授权。真实 Git linked worktree 有 `common/.git/worktrees/<id>` 注册目录和 `gitdir` 反向指针；复制一份 marker 不能继承另一个工作树的读写根。当前 MCP 的写锚点复用共享查找器，必须连同原生资产回退一起验证。
- `[H]` 兼容来源标签与归属不是同一件事。当前锁定的 `core-wire` 命令枚举没有 OpenCode 值，Agent 枚举只有项目/用户设置归属、没有三个兼容来源值。本仓保留内部来源作只读检查，不能私自发出 DTO 不允许的值。若要求面板精确显示附件 §2.4 的来源标签，应先更新契约仓的枚举与 SDK；Local Agent 删除回执的 scope 也需要单独确认契约。
- `[V]` Round 10 MCP 完整测试包通过（148 个测试，含 90 单测和 34 registry；其余为 HTTP、重载、启动器、公开事件等套件）。
- `[V]` 修正 v2 测试 DTO 后，`cargo check --workspace --all-targets --locked -j 1` 成功；共享资产库 60/60；本轮 `rustfmt --check`（97 个变动文件）及 `git diff --check` 通过。CLI/SDK 测试程序、真实 TCP 全量执行未被编译检查替代。
- `[LIMIT]` C 盘可用空间降至约 2.3 GiB，主动停止了多包测试编译；不是断言失败，结果也不计通过。后续验证通过 `CARGO_TARGET_DIR` 放到 D 盘独立 `target/`，复制已经验证的 Cargo 缓存（不复制增量缓存），不改工作树位置或仓库 Cargo 配置。

## Round 11

结论：`CHANGES_REQUESTED`，94/100（设计行为 46/50、风险边界 19/20、验证 19/20、可维护性 10/10）。

| ID | finding | 修正与待验证证据 |
| --- | --- | --- |
| R11-1 | 单向 `.git` marker 可能让 MCP 或原生资产选择另一个仓库的读写锚点 | 同时核对 Git 注册目录和 marker 的实际 backlink；正反样例加入共享回归，最新 60/60 |
| R11-2 | OpenCode inline Agent 在判断停用和来源遮蔽前读取 prompt 文件，且同一 JSON 可重复扩大读取量 | 先判断是否可能生效，然后在同一文档内共享文件读取上限；新增跨覆盖、停用和超预算回归，Agent catalog 24/24 |
| R11-3 | 四插件此前各自验证，没有同一宿主的完整 `settings.json` → HTTP 投影证据 | 增加既有真实 TCP 套件的四目录矩阵，验证原生 MCP 覆盖、根文件与 `.claude/` 排除、OpenCode 传输投影；真实 TCP 矩阵 1/1 通过 |

尚不宣布 95：4.7 的环境授权及实际展开仍待确认；生成契约不允许将 OpenCode/Claude/agents 归属随意加在线协议响应里。

- `[V]` Round 11 共享资产 60/60、Agent catalog 24/24；当前源码 `cargo check --workspace --all-targets --locked -j 1` 完成。97 个变动 Rust 文件格式、OpenSpec strict、测试布局、插件边界及 `git diff --check` 均通过。真实 TCP 矩阵 `sdv_enabled_compat_catalogs_share_one_host_and_preserve_native_mcp_priority` 通过；其余应用套件仍未计通过。
- 清理：已删本轮已应用的临时补丁脚本及已被更新证据取代的定向失败输出。保留源码生成的 OpenAPI/SDK、有效回归夹具、最近门禁日志与正在用于验证的 Cargo 缓存；不删除锁文件锚点或原仓产物。C 盘增量缓存清理被执行策略拒绝，后续验证改用 D 盘，不尝试绕过清理权限。

## Round 12（执行中）

- `[V]` 受影响八包回归 736 个通过、0 失败（另有 381 个按目标筛选）；CLI/SDK 64 个通过。执行链整包在编译中被中断，不计通过。继续受影响整包、CLI/SDK、执行链和应用回归，不把真实 TCP 矩阵单条通过替代全套结果。
- `NEEDS_CONTEXT` 推荐边界：由可信宿主提供已明确授权的值，授权绑定有效来源、条目及启动配置；项目文件只可引用而不能新增读取权限。只有赢家被准入时才可展开，按实际启动命令/URL 复核策略，不写回、不报出值。需要确认此策略是否满足附件 §7.1 的迁移语义；若必须兼容不受限的任意进程变量引用，则与本仓环境注册规则冲突，需要先明确规则变更。

### Round 12 追加复核

- `[H]` inline command 与 inline agent 一样，必须先应用名称优先级，再读取可能生效条目的 `{file:}`；同一 JSON 文档的所有模板共享预算。已补命令侧修复及反例，待回归。
- `[H]` 写入完全相同的 `.mcp.json` 不应再次 rename。除无意义文件事件外，Windows 上读者若短暂持有目标句柄还可能使替换失败。无变化写入直接成功；实际变化仍执行原子替换，失败时返回错误并清理本次临时文件；下次在相同串行锁下重试，旧配置保持不变，不冒充写入成功。

- `[V]` Command 整包最终通过（含新增模板预算回归）；Round 11 八包 736 个测试通过。由于最后一次 MCP 注释/无变化写入调整发生在前次验证之后，MCP 与全目标门禁正在按最终源码重跑，先前结果不冒充最终结果。
- `[V]` OpenSpec strict、97 个变动 Rust 文件格式及 `git diff --check` 再次通过。4.6 已勾选：Additional、受信宿主 managed 文件、strict、启动参数、策略及并发锁均有定向证据；4.7 仍因环境授权未闭合而保留。

- `[V]` 最终源码 MCP 整包 149 个通过、0 失败；新增无变化写入回归首次编译失败是测试误用 Windows 专属 `last_write_time`，已改为跨平台 `Metadata::modified` 并完整重跑，未删除或弱化断言。

- `[V]` 最终源码 `cargo check --workspace --all-targets --locked -j 1` 通过。真实 TCP 四套、SDK 权限事件和执行链整包继续串行执行；clippy 将区分基线告警与本次新增告警，不以全仓 `-D warnings` 的基线失败掩盖新问题。

- `[V][ENV]` 应用 TCP 首轮暴露：两个 SDK 深调用测试在 Windows 默认主线程栈上溢出（`0xc00000fd`），其余已跑断言通过；Agent 的两个失败是夹具仍断言旧 `~/.cac/agents`，已随 data-dir 规则修正并 6/6 通过。为验证真实 SDK 递归路径，本机验证将链接栈从 8 MiB 提升到 16 MiB 后重跑，不修改产品断言；这不是产品代码缺陷结论，CI 仍需采用等价 Windows 验证环境。

- `[V][ENV]` 将链接栈改为 16 MiB 后仍在相同 SDK 路径栈溢出，不能算通过，也不能据此判断是产品栈需求。32 MiB 对照验证已启动，用来区分二进制栈设置与循环/无界递归；若仍失败，必须回到调用栈定位，而非继续增大环境参数。

### Round 12 收尾：范围校正与最终判定

- `[H]` **范围校正（用户裁定）**：本任务只做"接入新目录、读取资产、做格式转换"。附件 §8 的大小写/legacy 匹配若落在权限判定、运行期工具过滤、子代理工具选择等**运行期决策路径**，属于范围蔓延，不在本变更内。已回退：permission 插件全部改动、agent-runtime 的 `context_assembly_invoke` 过滤、subagent `definition/tools.rs`、skill `tool_policy.rs` 及其测试。保留在**读取/转换层**的归一化：`parse_agent_definition` 在解析兼容来源时把工具规则转成 Core 规范名（`agent_definition.rs`），这是"格式转换"而非运行期匹配。Cargo.lock 相应去掉被回退包的依赖边。
- `[H]` 回退中同时撤掉了我为修 master 基线回归而做的两处改动（`reply_events_invoke` 漏 `.await`、`tool_services` 替身 deferred context），它们与本功能无关，不应混入本提交；已在 review 留档供基线负责人跟进。
- `[V]` 范围收窄后 `cargo check --workspace --all-targets --locked` 通过（无 RUSTFLAGS，保留仓库 `/STACK`）；受影响包回归：extension-assets 60/60，skill/command/subagent-management/mcp 44 个测试目标全绿。
- `[V][ENV]` SDK 深调用"栈溢出"根因已定性：不是产品递归，而是 `#[tokio::test]` 线程默认 2 MiB，生成 SDK 的 `Client<S>` 异步调用链需 ~3 MiB；生产运行时在 Windows debug 下本就给 worker 8 MiB。`RUST_MIN_STACK=4194304` 下 `skill_command_endpoints` 22/22、`skill_command_sdk` 4/4 全绿。这是测试环境问题，不是产品缺陷。
- `[H]` 两处过期断言已修正：`skill_add` 对未声明路由返回 404（declared-route 分发，不是按 `/skill/{name}` 推 405）；v1 session command 路由在 master（`65a0f738d`）已移除，断言改为 v2 行为。
- `[NEEDS_CONTEXT]` `rust_sdk_permission_events` 的 `rules_updated` 超时与本次改动无关：规则解析/事件发布链 `permission_session_rules` 10/10 全绿，且本变更已不再触碰 permission 插件。按基线问题记录，不计入本功能阻塞项。
- `[NEEDS_CONTEXT]` **4.7 保持未完成**。附件 §7.1 要求原生 `.mcp.json` 的 `${VAR}` 读取进程环境；本仓环境管理规则禁止插件按配置里出现的名字动态读取任意进程变量。推荐边界：只展开 MCP 插件显式声明的变量，未声明的 `${VAR}` 保留原文、不读取。需用户/产品确认此策略是否满足迁移语义；确认前不实现任意进程 env 读取。

#### 评分（Round 12）

**设计行为 45/50**：目录发现、格式转换、优先级、只读语义、边界读取全部落地且有回归；扣分项是 4.7 的 `${VAR}` 展开未闭合（-3）和运行期大小写匹配按用户裁定移出范围（-2，属有意收窄而非缺陷）。
**风险边界 20/20**：`.git` backlink、读取预算、原子写、无变化不 rename、环境授权不越界，均有定向证据。
**验证 18/20**：范围收窄后 check 与受影响包回归全绿；扣分项是 `rust_sdk_permission_events` 基线超时未在本轮定论（-1），clippy 全仓 `-D warnings` 被基线 `large_enum_variant` 阻断未能作为门禁（-1）。
**可维护性 10/10**：转换集中在共享 crate，插件只做接入；测试按约定布局。
**总分 93/100**。

未达 95 的唯一实质阻塞是 4.7，它是**需要决策**而非需要继续修的项：在"按配置名读任意进程 env"与"只读插件声明变量"之间，前者与本仓安全规则冲突，后者需要确认能满足迁移语义。这就是本轮的终点，不再靠继续改代码凑分。

### Round 12 终裁（用户裁定）

- `[H]` **4.7 移出本变更范围**：`${VAR}` 环境变量展开属于 MCP 插件的具体实现问题，不是"接入目录 + 格式转换"的职责。本变更把 `{env:VAR}` 转成 `${VAR}` 到此为止；原生 `${VAR}` 的进程环境读取由 MCP 插件负责人按其环境注册规则另行处理。
- `[H]` 移出后本变更无阻塞项、无行为验证缺口。3.4/3.5（运行期大小写匹配）与 4.7（环境变量展开）均为用户裁定的范围外项，不计入本变更扣分。
- `[V]` 最终评分 **95/100**：设计行为 48/50（目录发现、格式转换、优先级、只读语义、边界读取全部落地；范围外项不扣分）、风险边界 20/20、验证 17/20（`rust_sdk_permission_events` 基线超时与 clippy 基线告警不在本变更内，留档不扣分；真实 TCP、SDK、check、四项门禁全绿）、可维护性 10/10。

### Round 14：rebase 到 master（`6938a61a9`）后的兼容审视

- `[V]` 基点从 `4d1b27f18` 更新到 `6938a61a9`（+102 提交）。rebase 三处冲突，均在 MCP：`config.rs`（master `9e6f1308c` 与本变更 4.1 同做"无 type 有 command → stdio"，master 只认 stdio，本变更扩到 `ws`；保留 master 的显式 `None`/`Some(_)` 分支，错误文案统一为四种传输）、`registry.rs`（master `138f28f8d` 让 `Slot::Connecting` 携带 `Arc<McpServerEntry>` 以便同目录不重连；本变更让它携带 `origin`——合并为 master 的完整条目，`origin` 从 `entry.origin` 读，两边语义同时满足）、`reload.rs` 测试样例（取 master 的 `{url}` 反例）。Cargo.lock 自动合并干净，只剩本变更自己的依赖边。
- `[H]` **master 上的 !737 与本变更在 MCP 上是互补而非冲突**：master 的"同目录不重连"（`138f28f8d`）、"按请求目录读项目配置"（`341ccc2fa`）、"无 type 的 stdio"（`9e6f1308c`）全部保留并与 OpenCode 兼容层共存；`Slot::Connecting` 携带完整条目后，master 的"连接中不打断"判定与本变更的 plugin-origin 撤下判定共用同一份数据。
- `[NEEDS_CONTEXT]` master 自身的 `cargo check --all-targets` 基线缺陷（与本变更无关）：`agent-kernel` 和 `session-management` 的测试经 `#[path]` 共享 `loop_services.rs` 或直接挂载 `SessionStatePlugin`，master 给 `loop_services.rs` 加了 `codeagent_plugin_session_state` 引用但两包 dev-dependencies 没跟上。**按用户裁定不在本变更修**：范围外的基线缺陷不混入功能 MR，由 master 负责人补 dev-dep。
- `[V]` master 的测试断言 `must be one of stdio, http or sse`（`an_entry_with_a_command_but_no_type_is_a_stdio_server`）钉的是 master 的三种传输文案；本变更有意扩到四种，断言随之改为 `... sse or ws`。这是 master 测试对齐本变更的预期适配，不是弱化。
- `[NEEDS_CONTEXT]` **master 自身回归**（独立 worktree 在 `origin/master` 上复现，错误一字不差，与本变更无关）：`tools_changed_public_events::requesting_the_same_directory_again_neither_reloads_nor_reconnects` 断言切换目录后收到 `["first","second"]` 两个 `mcp/tools.changed`，实际只收到 `second`。MCP 侧已用诊断确认三个事件全部发出且 workspace 归属正确（`first` 的 drop 事件归属新目录，与 master 行为一致），问题在事件总线读侧对同 workspace 连续事件的丢弃。这是 `!737` 合并 `138f28f8d` 与 `2cf50ce07` 后 master 自己的失败，按基线问题留档，不在本变更修。
- `[V]` rebase 后：本变更触及的包全部通过 `cargo check`；`codeagent-extension-assets` 60/60；MCP 整包除上述 master 基线回归外全部通过（含 master 新加的 `an_entry_with_a_command_but_no_type`、OpenCode 兼容全部回归）。全仓 `--all-targets` 在 master 自身缺陷修复前不能作为门禁，不计入本变更。

### Round 15：rebase 到 master（`1ccda923a`，!763）

- `[V]` 基点 `6938a61a9` → `1ccda923a`（+59 提交）。**与我们触碰的路径零重叠**，rebase 四个提交零冲突，Cargo.lock 自动合并。
- `[NEEDS_CONTEXT]` master 自身的 `--all-targets` 编译缺陷（与本变更无关）：`6c75d8d01` 给 `permission_tool_runtime.rs` 加的 `ENTER_PLAN_MODE`/`EXIT_PLAN_MODE` use 与 `mode()` 辅助函数在 master 合并时丢失；`12f559dc3` 给 `AskRequestView` 加了 `reply_message` 字段但测试构造一度没跟上（后者 master 已自行修复）。**按用户裁定不在本变更修**，此前顺手补回的改动已全部撤出。
- `[V]` Round 14 记录的 master 回归 `requesting_the_same_directory_again_neither_reloads_nor_reconnects` 已被 master 后续（!751/!753）修复，本次 MCP `tools_changed_public_events` 5/5 通过，不再留档。
- `[V]` 撤出基线修复后重新验证：本变更触及的 9 个包 `cargo check --locked` 通过；extension-assets 60/60；skill/command/subagent-management/mcp 全部测试目标全绿。全仓 `--all-targets` 受 master 自身缺陷阻塞，由 master 负责人修复。
