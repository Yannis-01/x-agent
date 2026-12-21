# 权限决策主流程一期详细设计（p2 规则、p3 决策编排、p4 审批）

## Context

状态：业务决策已在本会话逐项对齐，本文是待审查的实现方案，Rust 代码尚未修改。p1 会话权限模式的设计见 `session-permission-mode-p1/design.md`；p5 规则增删改查接口属于二期，不在本文范围。

当前代码已有：规则内存存储与匹配扩展接口（只有工具名等值、JSON 字段等值两个参考匹配器）、`PermissionMode` 扩展接口（没有六种模式的实现）、可独立调用的 `EvaluatePermission`（先模式后规则再统一合并，顺序与设计不符）、独立审批插件（默认 120 秒超时，拒绝只影响当前请求）。

### 横切约定

策略: 翻译→重构
参考源: `D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/13-three-layers-design.md`（第 3～9 节）、`01-evaluate-permission.md`（内置安全基线规则详细清单、内置规则匹配预处理）、`07-create-permission.md` 与 `08-reply-permission.md`（超时、级联拒绝、始终允许）。路径均相对于 `D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/`。

- 设计稿里的类型名按本仓库命名约定转换：`DecisionEngine` 对应 `EvaluatePermission`，`PermissionModeStrategy` 对应 `PermissionMode`，`RuleProvider` 对应规则模块，`ApprovalProvider` 对应现有审批服务。
- 与设计稿不同并已由用户确认：权限判断返回 Allow / Deny / Ask 三态，编排层不调用审批、不等待回复；未配置超时永不超时。
- 三处外部依赖只预留调用位置并标注中文 TODO：配置插件的规则读取与写入方法、会话模块按 sessionId 查询工作目录的方法、工具模块的 `tool.waterfall` 事件。接通之前分别用插件配置里的规则数据、插件配置里的默认工作目录、内部直接调用来验证。
- 配置文件只经配置插件读写。插件装卸、服务引用、任务生命周期由 Cordis 负责。
- 测试放在 crate 的 tests/ 目录；本文的 Test Function 均为规划中的测试。

### 知识路由

tags: [async]
routed_skills: [rust-async]

沿用现有 Tokio 与 `PermissionFuture`；数据锁不跨 await，异步接口保持 Send。PB-A、PB-C 查询能力当前不可用，依据本地源码与设计稿。

## Goals / Non-Goals

目标：一次工具调用能按"系统白名单 → 规则 → 模式 → 路径安全"得到三态结果；审批插件按新的超时、级联拒绝和始终允许语义工作。

边界：不实现规则增删改查接口、规则变更通知、规则范围查询；不修改工具模块；不实现 UI 与 HTTP 接口。

## Decisions

### 文件结构

路径缩写：C=`crates/core/contracts/core-contracts`，S=`crates/core/contracts/core-services`，P=`crates/core/plugins/agent-permissions-and-security/authorization-and-approval`。标注"新增"的文件为新建，其余为现有文件。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| C/src/permission_rules/model.rs | 增加 `PermissionRuleSource` 与规则来源字段 | 13-three-layers-design.md:188-200 | 2 |
| P/src/permission_rules/parse_permission_rules.rs（新增） | 解析 `ToolName` 与 `ToolName(content)` | 13-three-layers-design.md:188-200 | 2 |
| P/src/permission_rules/builtin_permission_rules.rs（新增） | 内置拒绝与询问规则常量 | 01-evaluate-permission.md:985-1012 | 2 |
| P/src/permission_rules/preprocess_permission_command.rs（新增） | 命令预处理与子命令拆分 | 01-evaluate-permission.md:1020-1025 | 2 |
| P/src/permission_rules/parse_permission_command.rs（新增） | 用 tree-sitter 做命令语法分析：拆分命令、识别命令位置的 cmd 及多层嵌套调用 | 01-evaluate-permission.md:1020-1025 | 2 |
| P/src/permission_rules/match_permission_rules.rs | Bash/PowerShell 与文件路径内容匹配 | 13-three-layers-design.md:349-378 | 2 |
| P/src/permission_rules/load_permission_rules.rs（新增） | 从配置插件读取规则并写入规则存储 | 13-three-layers-design.md:379-406 | 2 |
| P/src/permission_rules/evaluate_permission_rules.rs | 规则模块作为可选检查项接入编排的适配，保持现有写法 | 现有实现 | 2 |
| P/src/permission_rules/manage_permission_rules.rs | 保留存储、事务与版本；把逐条合并的判断循环改为按 D2-3 的顺序判断 | 13-three-layers-design.md:282-347 | 2 |
| C/src/permission/permission_mode.rs | 模式接口改为接收规则结果 | 13-three-layers-design.md:426-468 | 3 |
| C/src/permission/model.rs | `input` 改为 JSON 值，`Evaluation` 增加规则结果与路径判断能力 | 13-three-layers-design.md:70-79、426-468 | 3 |
| S/src/permission/get_permission_mode.rs | 适配新的模式方法名 | 本文 D3-1 | 3 |
| P/src/permission_modes/default_mode.rs（新增） | default 模式决策 | 13-three-layers-design.md:483-499 | 3 |
| P/src/permission_modes/plan_mode.rs（新增） | plan 模式决策 | 13-three-layers-design.md:501-531 | 3 |
| P/src/permission_modes/accept_edits_mode.rs（新增） | acceptEdits 模式决策 | 13-three-layers-design.md:533-561 | 3 |
| P/src/permission_modes/bypass_permissions_mode.rs（新增） | bypassPermissions 模式决策 | 13-three-layers-design.md:563-584 | 3 |
| P/src/permission_modes/dont_ask_mode.rs（新增） | dontAsk 模式决策 | 13-three-layers-design.md:586-604 | 3 |
| P/src/permission_modes/auto_mode.rs（新增） | auto 模式决策与分类器调用 | 13-three-layers-design.md:606-674 | 3 |
| P/src/permission_evaluate/check_system_permission_whitelist.rs（新增） | 系统白名单 12 项检查 | 13-three-layers-design.md:98-186 | 3 |
| P/src/permission_evaluate/check_path_in_working_directory.rs（新增） | 允许目录集合与路径归一化 | 13-three-layers-design.md:823-833 | 3 |
| P/src/permission_evaluate/check_permission_path_safety.rs（新增） | 目录范围、点文件、cd+git 检查 | 13-three-layers-design.md:762-821 | 3 |
| P/src/permission_evaluate/evaluate_permission.rs | 重写为四层编排 | 13-three-layers-design.md:965-1000 | 3 |
| | P/src/permission_evaluate/get_permission_check_rules.rs | 取得本次使用的可选检查项，继续保留 | 现有实现、本文 D3-4 | 3 |
| P/src/permission_evaluate/merge_permission_results.rs | 不再使用，确认无其他引用后删除 | 本文 D3-4 | 3 |
| P/src/permission_approval/config.rs | 默认超时改为可选 | 08-reply-permission.md:374-380 | 4 |
| P/src/permission_approval/process_permission_approval.rs | 拒绝后级联取消同作用域 Pending 请求 | 08-reply-permission.md:127-137 | 4 |
| P/src/permission_approval_effects/settings_rule_grant.rs（新增） | 始终允许：把规则写入配置 | 08-reply-permission.md:104-116 | 4 |
| P/tests/permission_rules_evaluate.rs（新增） | 规则行为测试 | 本文 Test Design | 2 |
| P/tests/permission_decision.rs（新增） | 六种模式、白名单、路径安全、四层编排测试 | 本文 Test Design | 3 |
| P/tests/permission_approval_reply.rs（新增） | 超时、级联拒绝、始终允许测试 | 本文 Test Design | 4 |
| P/tests/support/permission_evaluate.rs | 迁移测试辅助 | 本文 D3-1 | 3 |

### D2-1. 规则数据从哪里来

规则按归属分两组存放，不再按会话各存一份：

| 组 | 包含的规则 | 存放方式 |
|---|---|---|
| 进程级 | 内置规则；用户全局配置与附加配置的规则；启动参数与命令行参数的规则 | 整个进程一份 |
| 工作区级 | 项目配置与项目本地配置的规则；“始终允许”写入配置文件的规则 | 按工作目录一份，同一工作目录的会话共用 |

“始终允许”增加的规则会写入配置文件（默认项目本地配置，或建议指定的来源），因此属于工作区。写入后在内存里立即生效，放进对应工作目录的工作区级规则。现有代码的规则存储和“始终允许”的内存授权都按会话存放，这两处改为按上述归属存放。判断一次调用时，使用进程级规则加上该会话工作目录对应的工作区级规则。

启动时读取一次配置规则；收到配置模块的变更通知后重新读取。变更通知方法提供之前只读取一次，并标注中文 TODO。

规则数据增加来源字段，取值：内置、用户全局配置、附加配置、项目配置、项目本地配置、启动参数配置、命令行参数、斜杠命令、会话。规则判断只区分"内置"与"用户"两类，用户类各来源合并使用，不按来源覆盖。

配置插件的读取方法提供之前，`load_permission_rules` 保留调用位置并标注中文 TODO，规则由插件配置里的初始规则数据提供，用于验证判断逻辑。

### D2-2. 规则字符串与匹配

规则字符串有两种形式：`ToolName` 表示整个工具；`ToolName(content)` 表示工具的某类内容。`Bash`、`PowerShell` 及其 `(*)` 形式的允许规则不能放行任何调用，必须使用内容级规则。

内容匹配按工具分三种：

| 工具 | 从输入里取什么 | 怎么匹配 |
|---|---|---|
| Bash、PowerShell | `command` 字段 | 精确相等、按词边界的前缀、`*` 通配 |
| Read、Write、Edit、Glob、Grep | `file_path` 字段 | 精确相等、`*` 通配 |
| 其他工具 | 不取内容 | 只支持工具级规则；内容级规则不命中 |

命令匹配之前先做预处理：去掉开头的环境变量赋值；PowerShell 参数缩写还原为完整形式并按不区分大小写比较；按 `;`、`|`、`&&`、`||`、换行拆成子命令并逐条检查。命令语法分析使用 tree-sitter（`tree-sitter-bash` 和 `tree-sitter-powershell` 两个语法包）：把命令解析成语法树，按语法树拆出会被执行的命令，引号里的分隔符不会被误拆；同时判断 `cmd` 是否处于被执行的命令位置，并递归分析嵌套在 `bash -c`、`powershell -Command`、`iex` 等里面的命令。`bash -c "cmd /c dir"`、`powershell -Command "cmd /c dir"` 属于嵌套调用，按内置拒绝处理；`Write-Host "请执行 cmd /c dir"`、`git commit -m "修复 cmd /c 的问题"` 里的 `cmd /c` 只是文字，不拒绝。语法分析不可用时退回按分隔符拆分和看第一个单词的办法。

### D2-3. 规则判断顺序与结果 A

```text
内置拒绝规则命中                         → Deny
用户拒绝规则命中                         → Deny
内置询问规则命中，且未被覆盖             → Ask
用户询问规则命中                         → Ask
用户允许规则命中                         → Allow
以上都未命中                             → Ask
```

内置询问规则在两种情况下视为被覆盖，继续往下判断：当前是 bypassPermissions 模式；或者非 bypass 模式下存在匹配本次调用的用户内容级允许规则。

结果 A 除了三态，还记录命中规则的来源、规则内容和未命中时的"无规则匹配"原因，供最终结果的解释使用。

三个虚拟规则名使用同一套规则表按名称匹配：`External_directory_read`、`External_directory_write`、`Dotfile`。

### D2-4. 内置规则

内置拒绝规则与内置询问规则按设计稿的清单逐类写入常量：

- 拒绝：Bash 与 PowerShell 递归删除根目录、家目录、Linux 系统目录、Windows 盘符根目录，以及命令位置的 `cmd /c`。
- 询问：递归删除任意路径、磁盘分区、逻辑卷、挂载与交换空间、PowerShell 的磁盘管理工具和各种别名的递归删除。

清单以类别加范围的形式书写，代码按范围展开成具体规则，避免手工抄录遗漏。

### D3-1. 模式接口与请求资料

`FrozenToolCall.input` 从字符串改为 JSON 值，权限模块从中读取 `command`、`file_path`、`isReadOnly`、`resolvedFilePath`。

`Evaluation` 增加两个字段：`rule_outcome`（结果 A）和 `paths`（路径判断能力，只提供"路径是否在允许目录内"一个方法）。`PermissionMode` 的判断方法改名为 `evaluate_permission_mode`，读取这两个字段做出决策。

`isReadOnly` 缺失时按写操作处理，因为写操作的规则更严格；`resolvedFilePath` 缺失时视为没有文件路径。这两条是本文补充的约定，已列入 Review Focus。

没有文件路径且工具声明为只读的调用不访问任何文件，不是文件操作：规则没有拒绝时在模式判断之前直接 Allow，与当前模式无关；显式的拒绝规则仍然优先。没有声明只读的调用不受影响。

### D3-2. 六种 permission mode 的决策

| 模式 | 结果 A 为 Deny | 结果 A 为 Allow | 结果 A 为 Ask |
|---|---|---|---|
| default | Deny | Allow | 只读且路径在允许目录内 → Allow；其余 → Ask |
| plan | Deny | Allow | 只读 → Allow；写 → Deny |
| acceptEdits | Deny | Allow | 写且路径在允许目录内 → Allow；其余 → Ask |
| bypassPermissions | Deny | Allow | Allow |
| dontAsk | Deny | Allow | Deny |
| auto | Deny | Allow | 调分类器：安全 → Allow；不安全 → Deny 或 Ask；不可用时只读 → Allow，写 → Deny |

每个模式一个文件、一个实现，按模式 ID 通过现有的模式查询能力找到。新增模式只需要增加一个实现，编排代码不出现模式名分支。六种内置模式由权限插件启动时通过现有的模式注册能力提供给 Cordis，编排按模式 ID 查找，不直接引用具体模式类型。bypassPermissions 的可用性沿用模式接口已有的可用性检查：非 root 进程、环境变量未禁用、配置未禁用三项都满足才可用；其中配置一项依赖配置插件的读取方法。进入 auto 模式时，按设计稿暂时停用危险的允许规则，并把被停用的规则记录在该会话的模式状态里；退出 auto 模式时恢复。

auto 模式通过现有的 `ModelProviderService` 发起一次分类请求，把工具名、输入参数和配置里的 auto 模式规则作为上下文，要求模型返回允许、拒绝或询问之一；无法解析的回复按不可用处理。

### D3-3. 系统白名单与路径安全

系统白名单实现设计稿的全部 12 项检查。读操作检查"可读写白名单"和"仅可读白名单"，写操作只检查"可读写白名单"，命中任意一项直接返回 Allow。

| 可读写白名单（5 项） | 仅可读白名单（7 项） |
|---|---|
| 会话计划文件、草稿目录、Agent 记忆文件、自动记忆文件、`.cac/launch.json` | 会话记忆目录、项目 `.cac/` 目录、工具结果目录、项目临时目录、tasks 目录、teams 目录、内置 skills 目录 |

会话计划文件、草稿目录、Agent 记忆文件、自动记忆文件、会话记忆目录、工具结果目录、项目临时目录这 7 项依赖具体会话的信息，由权限插件向会话模块查询后，缓存在该会话权限记录的会话路径字段里；该字段在 p1 的设计中定义，只作为缓存，不提供设置方法。来源接通之前这些路径为空，检查项保留。

路径安全按顺序执行，结果 B 为 Deny 时直接返回：

1. 有文件路径且不在允许目录内：按读或写查询对应虚拟规则，未配置时为 Ask；配置为 Allow 时继续后面的检查，结果 B 不变。
2. 写操作且目标是点文件：查询 `Dotfile` 规则，未配置或为 Allow 时继续；配置为 Deny 时在所有模式下返回 Deny；配置为 Ask 时只在限定目录的四种模式下返回 Ask，bypassPermissions 和 auto 保持模式结论。虚拟规则查询区分“未配置”和“显式配置为 Ask”。
3. 没有文件路径且工具是 Bash：检查 cd+git 组合，命中返回 Deny。这是内置的拒绝类检查，在包括 bypassPermissions 和 auto 在内的所有模式下生效；auto 模式下分类器先被调用，结论随后被改写为 Deny。
4. 以上都没有改变结果，返回结果 B。

允许目录由两部分组成，权限插件只记录这两项：

- 会话的工作目录和原始工作目录：向会话模块查询后缓存在会话权限记录里。
- 额外目录：从配置里读取 `permissions.additionalDirectories`，和工作区级规则放在一起，按工作目录存放。

设计稿列出的其他来源不需要单独记录：命令行追加的目录由启动流程写入配置，运行时追加的目录在用户选择“始终允许”后写入同一项配置，两者都会在读取配置时一起取得。运行时追加依赖配置模块的写入方法和变更通知，方法提供之前保留中文 TODO。

待确认：启动时命令行追加的目录是否会出现在权限插件读到的配置里，需要配置模块确认；如果不会，再增加进程级的记录。

点文件定义为路径中任意一段以 `.` 开头。cd+git 组合定义为：同一条命令里先 `cd` 到允许目录之外的位置，之后又执行 `git` 子命令。这两条设计稿没有展开，是本文补充的约定，已列入 Review Focus。

### D3-4. 四层编排

```text
evaluate_permission(请求)
  1. 按 sessionId 取得会话权限记录和工作目录
  2. 读取 input 里的 isReadOnly 与 resolvedFilePath
  3. 系统白名单：命中 → 返回 Allow
  4. 规则判断 → 结果 A；结果 A 为 Deny 时立即返回 Deny，不执行第 5、6 步
     结果 A 为 Allow 或 Ask 时继续
  5. 找到当前模式，evaluate_permission_mode(结果 A, 输入, 路径判断) → 结果 B
  6. check_permission_path_safety(结果 B) → 最终结果
  7. 返回 Allow / Deny / Ask 及原因
```

编排代码只负责调用顺序和传递结果，并且不直接引用规则模块。规则继续作为可选检查项接入：编排通过现有的 `get_permission_check_rules` 取得检查项，一期只有规则这一个检查项，它的判断结果就是结果 A，不做合并；一个检查项都没有时结果 A 为 Ask。以后如果接入多个检查项，多个结果如何处理需要另行设计。这样以后去掉规则，只需要移除规则这个检查项，编排不用改。`merge_permission_results` 不再被使用，确认没有其他引用后删除。路径安全层查询虚拟规则时，用虚拟工具名构造一次判断，交给同一批检查项完成。现有代码需要调整的只有顺序：从"先模式后规则"改为"先规则后模式"。

工具模块的 `tool.waterfall` 事件提供之后，在插件入口增加"事件转请求"的一段代码，再注册监听；在此之前入口保留中文 TODO。

### D4-1. 审批超时

`ApprovalConfig` 的默认超时从固定 120 秒改为可选：未设置表示永不超时。等待时长来自配置里的 `permissionWaitTimeoutMs`：正数按该值超时；未配置、0 或负数都表示永不超时。到期后请求变为 Expired，等待方得到的结果等同于拒绝。

配置读取方法提供之前，该值由插件配置提供。

### D4-2. 级联拒绝

用户对某个请求选择拒绝并提交成功后，审批插件找出同一会话作用域下所有仍在等待的请求，逐条转为 Cancelled，并记录是由哪个请求的拒绝引起的。被级联取消的请求，等待方得到的结果等同于拒绝。

批准一个请求只影响该请求本身。会话销毁时批量取消的行为保持不变。

### D4-3. 始终允许

始终允许在批准本次请求的同时，执行创建请求时确定的授权方案：

| 方案 | 效果 | 一期状态 |
|---|---|---|
| 写入内存规则 | 增加一条允许规则 | 已有，保留 |
| 切换会话模式 | 把会话切到指定模式 | 已有，保留 |
| 写入配置文件 | 把允许规则写入指定来源的配置 | 新增；调用配置插件的写入方法，方法提供前预留调用位置 |

授权方案执行失败时，本次批准仍然有效，并在结果里标明长期授权没有生效。

### D3-5. 拒绝与超时计数

- **拒绝计数**：auto 模式下记录该会话被分类器拒绝的次数。连续达到 3 次或累计达到 20 次后，该会话不再自动判断，改为询问用户，并在结果原因里提示 Agent 停止重试；用户正常回复后重置连续计数。计数保存在该会话权限记录的模式状态里。
- **超时计数**：审批插件按会话作用域记录连续超时的次数。连续达到 5 次后，等待结果里附带

- [配置、会话、工具三处依赖尚未提供] → 调用位置集中并标注中文 TODO，接通时只改对应位置；在此之前不能声称主流程已与外部联通。
- [PowerShell 语法包成熟度较低] → 已用典型嵌套命令验证识别效果；语法分析失败时退回按分隔符拆分和首词判断，并保留对应测试。
- [auto 模式依赖模型回复] → 无法解析的回复按不可用处理，只读放行、写拒绝。
- [级联拒绝会取消用户尚未查看的请求] → 这是用户确认的行为；结果里记录取消原因，便于解释。

## Migration Plan

本次只交付设计。实施时先迁移公共契约与受影响的测试调用方，再替换编排实现；旧测试中与已确认行为冲突的断言随行为一起修改，其余回归保留。

## Open Questions

- 配置插件的读取、写入方法与会话模块的工作目录查询方法的具体 Rust 服务类型，待提供方确定后接入。
- 工具模块 `tool.waterfall` 事件的字段与返回值包装，待提供方确定后接入。
- 命令行追加的目录是否进入 `permissions.additionalDirectories`，待配置模块确认。


## Test Design

### 测试策略

三个新增的 tests/ 文件都通过公开接口验证：规则通过 `EvaluatePermissionRules`，编排通过 `EvaluatePermission`，审批通过 `PermissionApprovalService`。模式判断用例按"六种模式 × 三种结果 A"逐项覆盖；白名单 12 项逐项覆盖读、写两种操作。

### Spec → Test 映射

| 行为 / Scenario | 前置 | Test Function | Type | 期望值与依据 |
|---|---|---|---|---|
| Rule evaluation order | 依次只配置一类规则命中 | sdv_rules_priority | sdv | 按顺序得到 Deny、Deny、Ask、Ask、Allow；都未命中为 Ask [13-three-layers-design.md:282-347] |
| Tool-level allow blocked | 用户允许 `Bash` 与 `Bash(*)`，调用 Bash | sdv_rules_tool_allow_blocked | sdv | 不因此 Allow，结果为 Ask [design.md D2-2] |
| Builtin ask overridden | 内置询问命中，非 bypass，有或无内容级允许 | sdv_rules_builtin_ask_override | sdv | 有内容级允许则继续判断；没有则 Ask；`Bash(*)` 不构成覆盖 [01-evaluate-permission.md:1014-1018] |
| Builtin deny not overridden | 内置拒绝命中，同时有用户允许 | sdv_rules_builtin_deny | sdv | Deny [01-evaluate-permission.md:1014-1018] |
| Cmd invocation detection | 命令位置直接调用 cmd，或经 bash -c、powershell -Command、iex 等多层嵌套；以及 cmd 只出现在文字里 | sdv_rules_cmd_invocation | sdv | 前者 Deny，后者不因此拒绝 [01-evaluate-permission.md:1020-1025] |
| Command preprocessing | 环境变量前缀、PowerShell 缩写与大小写、复合命令 | sdv_rules_preprocess | sdv | 预处理后各子命令分别匹配 [01-evaluate-permission.md:1020-1025] |
| Virtual rule by name | 分别配置三个虚拟规则名的允许、拒绝、询问 | sdv_rules_virtual | sdv | 按名称命中并返回对应结果 [13-three-layers-design.md:835-845] |
| Mode decisions | 六种模式各自接收 Deny、Allow、Ask | sdv_mode_decision_matrix | sdv | 18 种组合符合 D3-2 的表 [13-three-layers-design.md:470-478] |
| Auto classifier unavailable | auto 模式，结果 A 为 Ask，分类器不可用，分别只读与写 | sdv_mode_auto_unavailable | sdv | 只读 Allow，写 Deny [13-three-layers-design.md:639-654] |
| Whitelist hit and miss | 12 项白名单逐项提供路径，读与写各一次，再移除路径 | sdv_whitelist_entries | sdv | 读操作 12 项都 Allow，写操作只有 5 项 Allow；未命中继续判断 [13-three-layers-design.md:98-186] |
| Path safety order | 结果 B 为 Deny 且路径在目录外并配置外部允许 | sdv_path_safety_deny_kept | sdv | 仍为 Deny [13-three-layers-design.md:773-777] |
| External directory ask kept | 结果 B 为 Ask，路径在目录外，外部读取配置为 Allow | sdv_path_safety_external_allow | sdv | 继续检查，最终仍为 Ask [13-three-layers-design.md:787-797] |
| Dotfile and cd-git checks | 写入 `.git/config`；Bash 命令 cd 到目录外后执行 git | sdv_path_safety_dotfile_cdgit | sdv | 前者按 Dotfile 规则；后者 Deny [13-three-layers-design.md:800-819] |
| Orchestration order | 白名单命中且同时配置拒绝规则 | sdv_orchestration_whitelist_first | sdv | Allow，规则层未执行 [13-three-layers-design.md:965-1000] |
| Rule deny short-circuits | 结果 A 为 Deny，当前为 bypass 模式 | sdv_orchestration_rule_deny_short_circuit | sdv | 直接 Deny，模式判断与路径安全检查不执行 [design.md D3-4] |
| Four-layer examples | 按设计稿示例逐个构造会话、规则与路径 | sdv_orchestration_examples | sdv | 各示例的最终结果与设计稿一致 [13-three-layers-design.md:965-1000] |
| Missing read-only flag | 输入没有 isReadOnly，plan 模式，结果 A 为 Ask | sdv_input_missing_read_only | sdv | 按写操作处理，结果 Deny [design.md D3-1] |
| Denial threshold | auto 模式，分类器连续或累计拒绝达到阈值 | sdv_mode_denial_threshold | sdv | 达到阈值后改为 Ask 并带停止重试提示；正常回复后连续计数清零 [design.md D3-5] |
| Auto strips dangerous allows | 进入 auto 模式后判断被停用的允许规则，退出后再判断 | sdv_mode_auto_strip_rules | sdv | 进入期间不命中，退出后恢复命中 [13-three-layers-design.md:660-672] |
| Timeout unset | 未配置超时，创建请求后推进时钟超过原 120 秒 | sdv_approval_no_timeout | sdv | 请求仍为 Pending [08-reply-permission.md:374-380] |
| Timeout configured | 配置正数超时，推进时钟到截止时间 | sdv_approval_timeout | sdv | 请求 Expired，等待结果等同拒绝 [design.md D4-1] |
| Timeout streak | 配置超时，同一会话连续 5 次超时 | sdv_approval_timeout_streak | sdv | 等待结果附带可能无人值守的提示；正常回复后清零 [design.md D3-5] |
| Reject cascades | 同作用域三个 Pending 请求，拒绝其中一个 | sdv_approval_reject_cascade | sdv | 另外两个 Cancelled，等待结果等同拒绝 [08-reply-permission.md:127-137] |
| Approve does not cascade | 同作用域三个 Pending 请求，批准其中一个 | sdv_approval_once_isolated | sdv | 另外两个仍 Pending [design.md D4-2] |
| Always effects | 三种授权方案各执行一次 | sdv_approval_always_effects | sdv | 内存规则、会话模式生效；写配置在方法提供后验证 [08-reply-permission.md:104-116] |
| Always grant visible to rules | 始终允许写入内存规则后，再判断同一调用 | sdv_approval_always_rule_applies | sdv | 规则层结果 A 为 Allow [design.md D4-3] |
| Effect failure keeps approval | 授权方案执行失败 | sdv_approval_effect_failure | sdv | 本次批准有效，结果标明长期授权未生效 [design.md D4-3] |

集合覆盖：规则来源 9 个取值逐一解析；模式 6 个取值 × 结果 A 3 个取值；白名单 12 项 × 读写 2 种；虚拟规则名 3 个 × 允许、拒绝、询问 3 种。

## Review Focus

1. 输入缺少 `isReadOnly`：按写操作处理，不能默认当作只读放行。由 sdv_input_missing_read_only 覆盖。
2. 写入项目 `.cac/` 目录下的文件：该目录属于仅可读白名单，写操作不从白名单放行，进入点文件检查。由 sdv_path_safety_dotfile_cdgit 覆盖。
3. 多层嵌套后调用 `cmd /c`，以及只作为文字出现的 `cmd /c`：前者拒绝，后者不拒绝。由 sdv_rules_cmd_invocation 覆盖。
4. 会话尚未取得工作目录时发起含文件路径的调用：按默认目录判断，并在结果原因中标明使用了默认目录。由 sdv_orchestration_examples 覆盖。
5. 级联拒绝遇到已经开始执行授权方案的请求：已批准的请求不受影响。由 sdv_approval_reject_cascade 覆盖。
