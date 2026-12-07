## Context

Core 主线基线为 `816d2de6`，Contracts 为 `7d066837`。本阶段从契约 `cac84050` 和 Core `23cb17f2` 开始复核。首轮验收的 Core `b2a2dbf5` 锁定 Contracts `75726433`。本次评审后的契约锁更新至 `b5b5db3d`，配置契约的改动仅涉及 `FileSystemProfile` 的差异材料预算。此次 RustBot 单阶段覆盖两仓共用的服务和消费方。真实工作目录来自临时目录，生产 Profile 与 Cordis 装配路径贯穿系统测试。

### 横切约定

策略: 翻译→重构
参考源: CodeAgentDesign `d06091b` 的《详细设计-内核-基础设施-10-文件系统能力》197–406、441–453；DSH `4b399c39` 的 `packages/fs/fs/src/index.ts`、`packages/fs/fs-local/src/index.ts`。

平台路径保留原生名称。整读和差异材料有独立预算。调用者传入取消令牌。单文件变更在提交前检查条件。已发布的目的文件必须出现在移动回执中。沙箱策略、模型审批和呈现预算由相应上层组件负责。

### 知识路由

tags: [async, c-ffi]
routed_skills: [rust-async, rust-ffi]

## Goals / Non-Goals

验证 18 个方法通过 Core 发布的服务可用，调用间按目标和版本衔接。Linux 和 Windows 的交叉编译与宿主原生测试分别记录。远端发布以及沙箱后端另行交付。

## Decisions

### 文件结构

| 仓库与路径 | 职责与依据 |
|---|---|
| CodeAgentContracts 的 `crates/fs-contracts/src/{fs.rs,services/file_system.rs}`、`crates/configuration-and-feature-flags-contracts/src/config/file_system.rs` | 公共方法、可选旧正文、部分成功、资源回收及配置默认值。基础设施详设 144–153、197–271、349–406。 |
| Core 的 `crates/core/plugins/infrastructure/fs/src/{file_system/,plugin/file_system.rs}` | 目标解析、同目标锁、有界 I/O、目的发布后清理源及代次退役。基础设施详设 274–406。 |
| Core 的 `crates/core/bootstrap/{src/service/runtime_plugins/file_system.rs,tests/file_system.rs}`、`crates/core/plugins/infrastructure/configuration-and-feature-flags/` | 传递及校验配置，从已发布的服务贯通所有方法。详设 441–480。 |
| Core 的 `crates/core/plugins/tools-and-extensions/{tool-fs,tool-fs-search}/` | 工具的授权、行分页、版本选择、回执预览、Grep 元信息测试替身。详设 23–37。 |
| Core 的 `crates/core/plugins/tools-and-extensions/tool-shell/tests/powershell_foreground.rs` | 按值迭代的测试消耗 ShellKind，在既有测试中修正比较表达式以恢复全目标编译。 |

### D1-1. 复用同一服务与目标

从 LocalService 获取 FileSystemService，向下一次调用传递上次返回的目标或版本。外部观察由宿主磁盘读取、重新列目录和超时内停机给出。纯路径映射无需启动文件 I/O。

### D1-2. 拆分已提交与未提交的结果

创建与覆盖使用显式意图；既有目标使用版本守卫。移动先稳定排序取得两把锁，再发布目的并清理源。版本不匹配和目的已提交后的源清理失败采用不同结果。上层只从实际提交回执构造预览。

Unix 的条件删除和移动源清理共用一条路径。实现先核对版本，再通过已打开的父目录将当前目录项原子移入同目录的私有暂存区。只有实际取得的文件与观察到的文件匹配时才删除。若取得了编辑器刚保存的替换文件，则以禁止覆盖的方式恢复原名并报告 `StaleVersion`。若原名已被下一次保存占用，两份内容均保留，调用者可从错误中取得暂存路径。进程在移入和清理之间中断时，暂存项可能留在磁盘上。

Linux 和 macOS 在分配暂存目录遇到 `ENOSPC` 或 `EDQUOT` 时，可用禁止覆盖的重命名把条目移入同一文件系统上已有的目录，继续复用捕获后的核验与恢复逻辑。原父目录必须由当前用户控制且其他用户无写权限。若原父目录共享，则寻找仅当前用户可访问的祖先目录。缺少受保护的目录、文件系统不支持禁止覆盖的重命名，或连目录项也无空间时，调用方收到错误，原文件得以保留。

### D1-3. 枚举、补丁、监听与分页的边界

目录中无法解析的循环链接以 `Other` 返回，大小与版本留空，其他条目可继续使用。补丁按前向游标匹配原文，EOF 块同样受游标约束。序列化逐行保留已有的 LF 或 CRLF，包括末尾空行。

监听回调可请求关闭自身。回调同步等待自身关闭时，服务发起取消并返回 `IoError`，调用方在回调外再次等待可取得完整清理确认。Read 在授权后、打开文本流前记录版本，每一页在发布前复核版本，包括达到行数或字节上限而提前结束的页。版本变化或目标消失时丢弃整页，提示重试。

## Risks / Trade-offs

OS 通知可重复或合并，测试按状态失效等待并复核磁盘。收不到通知时限时失败。外部进程并不共享提供方的锁，用户可见的版本冲突由发布前核验和回执表达。

## Test Design

功能由跨仓契约检查、插件集成和真实 Core 启停共同验证。以下函数名是可单独重跑的测试过滤条件。详设行号使用上述固定版本。

| 场景 | 前置与可观察结果 | 测试及依据 |
|---|---|---|
| Resolve and inspect a directory entry | Profile 指向临时目录；文件 URL、进程路径与列出的子目标指向该磁盘文件。 | Core 启停测试、`lists_immediate_entries_and_seeks_bounded_byte_windows`，详设 274–337。 |
| Parent stops being a directory | 先解析子文件，再把其父目录换为普通文件；对原目标调用 `stat` 得到 `Ok(None)`，带旧版本变更得到 `StaleVersion`，替代父目录的普通文件保持原样。 | `stat_reports_absence_when_a_parent_stops_being_a_directory`、`a_replaced_parent_invalidates_observed_mutation_versions`，详设 288–298。 |
| Read through a byte window and stream | 文件字节数超过整读预算；整读拒绝，窗口及流返回预期的原始字节和文本。 | Core 启停测试、`streams_utf8_and_retires_idle_readers`，详设 308–342。 |
| Edit, patch, move and delete using observed versions | 复用返回版本；陈旧修改保持磁盘原文，移动和删除后分别核对两个目标与目录。 | Core 启停测试、`patch_and_move_publish_only_the_complete_guarded_destination`，详设 349–398。 |
| A stale edit or same-target move also exceeds the text budget | 将旧版本与超限文本或补丁组合，验证 `StaleVersion`；同目标移动携带超限补丁仍返回 `SameTarget`。 | `mutation_identity_errors_precede_oversized_inputs`（公开入口），详设 373–389。 |
| A destination remains committed after source cleanup fails | 在目的发布后替换源，保留新源与目的并报告 RemovalFailed。 | `move_receipt_reports_the_hosts_actual_source_cleanup`（真实权限允许触发时），另用 `a_replaced_source_survives_cleanup_after_the_destination_commit` 确定性验证源被替换，详设 385–397。 |
| Shut down with open resources | 监听已就绪，流无人消费，Core 停机可在时限内完成；旧服务返回 Unavailable。 | Core 启停测试、`watches_an_absent_target_and_drains_open_subscriptions`，详设 167–181、336–346。 |
| Denied reads and bounded write previews | KIA 拒绝时读取计数为零；已有二进制文件可显式覆盖，回执的旧正文为空。 | `read_kia_deny_precedes_every_fs_operation`、`overwrite_reports_an_unavailable_before_image_without_claiming_an_empty_file`，详设 23–37、349–371。 |

## Review Focus

- 差异预算等于旧文件大小时，覆盖成功且旧正文为空。
- 跨块 UTF-8、文件末尾截断及无消费者的流均可确定地结束。
- 相向移动使用同一锁顺序，目的提交后的源替换不得清除新文件。
- 符号链接解析与删除作用于已确认的目标；目录枚举只返回一层。
- 含 CRLF/LF 的补丁保留未改上下文行的原始行尾。
