# CodeAgent 代码规则

## 提交与 Pull Request

- 提交标题使用 `[类型] 一句话描述` 格式。类型只能是 `Bug`、`Feature`、`Doc` 或 `Other`，区分大小写，右方括号后留一个空格。例如 `[Bug] 修复配置文件重建后的重载问题`。
- 创建 PR 时，使用目标仓库默认分支上的 [PR 描述模板](.gitcode/PULL_REQUEST_TEMPLATE.md)，保留小节和字段，并根据实际改动填写验证结果。通过 GitCode API 创建 PR 时，将填写后的模板作为 `body` 提交。
- 提交信息按 [commit message 模板](.gitmessage) 填写。「自测与验证」中的六个字段（含「验证截图」）各占一行，字段名和冒号用一对字面星号包裹，例如 `*类型：*`。本地 `commit-msg` 检查提交标题、双侧星号和「关联信息」中的 `*Refs / Closes：*` 字段。`Refs / Closes` 的值可以留空。在仓库根目录运行以下命令启用钩子和模板，已有自定义钩子目录时可在现有的 `commit-msg` 中调用 `scripts/check_commit_message.py`。

  ```sh
  git config --local core.hooksPath .githooks
  git config --local core.commentChar ";"
  git config --local commit.template .gitmessage
  ```

## 任务收尾与持久化内容清理

- 每项任务完成前都必须审查本任务及其涉及范围内的持久化内容是否仍需保留，包括仅修改规则或文档的任务。审查对象包括过期或重复的测试与夹具、临时脚本、测试输出、快照、报告、缓存、备份及被替代的文档。
- 对确认已无用途的内容执行清理；删除测试前确认相关行为已移除或仍有有效回归覆盖，删除备份和证据前确认已无恢复、验收或未关闭跟进项的需要。不得仅凭文件年龄、名称或未被 Git 跟踪就判定可删；用途不明或涉及其他未完成工作的内容保留并说明原因。
- 在任务完成说明中简要报告本次清理审查结果：删除了什么、仍需保留的候选项及原因；没有可删内容时也明确说明。清理后运行与受影响内容相称的检查。

## 外部 Git 依赖

- Cordis 框架（`cordis-rs`、`cordis-plugin-sdk`、`cordis-loader`）及其文档、API 生成链路和分层门禁在独立工程 CodeAgent-Cordis 维护；不在本仓修改、复制其实现或接口清单。
- 本仓通过根 `Cargo.toml` 的 `[workspace.dependencies]` 引入 CodeAgent-Cordis（`ssh://git@gitcode.com/rit-cac/CodeAgent-Cordis.git`）和 CodeAgentContracts（`ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git`）的默认分支，各 crate 使用 `workspace = true`。升级时用 `cargo update` 刷新依赖，`Cargo.lock` 记录解析到的提交。开发者和 CI 需要具备两仓的读取权限。本机联调可临时通过 Cargo `[patch]` 指向本地检出。
- Cordis 服务业务调用使用 `get` 返回的 `ServiceRef` 及 `call`/`call_async`；测试中的业务调用同样遵循此约定。配置、派生端口和拥有所有权的副本通过 `call` 提取；只有宿主接收接口要求 `Arc<S>`、比较服务的 Arc 身份，或必须持有不可克隆的旧服务验证其自身退役保护时，才显式获取原始 `Arc<S>`，例如使用 `get().trace(context.clone()).original().clone()` 或 Published 目录反射。生产代码、测试和示例均不得使用 Cordis 已移除的 `lookup_service`、`try_service`、`peek_service`；静态门禁只报告有 Cordis 类型或构造来源证据的调用，无法归因的接收者由全目标编译验证。提交前运行 `cargo check --workspace --all-targets --locked`。
- 插件只使用 `cordis-plugin-sdk`。`bootstrap`、`core-runtime-services` 和 `apps/server` 的测试可直接使用 `cordis-rs`。客户端（`clients/`）不得依赖 Cordis。
- 企业宿主在独立工作区接入 FlagHubSDK，通过 Core 的特性开关接口注入 provider。Core 的 Cargo 清单和锁文件不得引入 FlagHubSDK，包括测试和间接依赖。
- `python -B scripts/check_plugin_boundaries.py` 将外部 Git 依赖限定为 CodeAgent-Cordis 的框架包与 CodeAgentContracts 的契约包。路径依赖不得离开工作区。
- 运行证据、审计快照及性能结果只写入忽略的 `tmp/`、`target/` 或 CI 制品。

## Cordis 插件模块

- 插件设计先从业务目标、应有行为、状态与资源所有权推导职责和生命周期，再映射当前 rust-cordis 接口；不要直接用现有接口或示例限定插件设计。设计与接口存在差距时，先做[问题归因](docs/developer-guide.md#12-区分插件问题与框架问题)。
- rust-cordis 接口缺失、实现缺陷或只能绕行的问题，记录到 [followup 台账](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/cordis-followups.md)，明确插件和框架负责人并反馈。先用有边界且可验证的 workaround 推进开发；框架更新后由插件负责人完成替换和临时方案清理，在最终提交状态下重跑原复现及受影响回归，以通过结果关闭跟进项。
- 业务插件放在 `crates/core/plugins/<业务域>/<L2>/`，业务域使用 `docs/plugin-boundaries.md` 中的八个领域。`package.metadata.codeagent` 声明相同的领域及逻辑职责；每个已交付 L2 唯一一个 crate；Agent 核心插件与公共能力的契约在独立仓 CodeAgentContracts，按单元聚合为 `<名称>-contracts` crate（Service 槽在其 `services` 模块），每个单元的领域端口在 crate 的根模块；跨插件共享的基础契约在 `core-contracts`，事件语义在 `core-domain-events`，尚未按单元归位的传输 DTO 在 `core-wire`，Core 通过默认分支的 git 依赖引入；业务与扩展插件的端口、Service 槽和传输 DTO 放在 `crates/core/contracts/<插件>-contracts/`，由该插件的实现和直接消费方依赖，例如 `updates-and-operations-contracts`；归属按依赖方向判定，核心插件与公共能力消费或实现的契约进入契约仓。依赖 Core 自身 crate 或传输运行时的 Service 槽（HTTP 监听、边缘传输、Worker 宿主、生命周期、运维排空）放在 `crates/core/contracts/core-runtime-services/`；SDK、CLI 契约与插件清单也放在 `crates/core/contracts/`，其中插件清单由 `scripts/generate_core_plugin_catalog.py` 生成到 `core-plugin-catalog`。
- `crates/core/plugins/` 下的 Rust crate 统一使用 `src/plugin.rs` 作为 Cordis 适配入口。生命周期实现、类型化 Service 发布及代次控制集中在 `plugin` 模块，较大的适配按职责拆入 `src/plugin/`。
- 工具、模型和存储等业务实现保留各自的职责模块。插件入口通过 crate 根重新导出公共类型。验证插件生命周期的主集成套件使用 `tests/plugin.rs`。

## 环境变量

- [environment-management 插件](crates/core/plugins/infrastructure/environment-management/README.md) 只管理 Core 正常挂载后可无损接入的用户配置，例如会话压缩开关、Hook 超时和搜索服务凭据。插件自行决定支持 Settings、环境变量或两者。两套注册独立，不自动映射、同步或覆盖。同一功能支持两种配置时，由业务插件明确优先级并测试冲突行为。
- 在 `crates/core/plugins/` 中，业务插件生产代码只依赖契约仓发布的 `environment-management-contracts`。内置插件在自己的 `src/env_access.rs` 用 `declare!` 和 `Field::new` 声明精确名称，Cordis 就绪后用自己的 `ENVIRONMENT` 读取。运行时插件按需声明 Registry、Provider、Writer 依赖，通过 `ctx.get::<…>()` 和 `call` 用自己的上下文先注册再访问。禁止借用其他组件的声明、按前缀放行或失败后回退到系统 API。注册目录、临时存储和系统读写实现保留在环境插件私有模块中。挂载配置不提供变量读写接口。Bootstrap 只在正常业务插件装配时挂载环境服务。迁移前检查所有生产调用路径，确保读取时服务已就绪，保留原来的优先级、默认值、空值和错误处理。已存在的启动前读取和无服务入口沿用原实现，不为接入调整 CLI、数据库、Cordis 启动顺序或业务逻辑。
- 未注册读取返回 `None`，写入默认拒绝。写入须显式声明允许的 `Scope::Temporary`、`Scope::User` 或 `Scope::System`，禁止自动提权或降级到其他作用域。凭据标记 `.sensitive()`，不得记录值。`EnvironmentRegistry::catalog()` 可查声明者、文件和行号。
- 不要把系统探测、进程间参数或内部调试状态注册成用户配置。新增内部状态用参数或服务传递。业务插件禁止新增直接读写、枚举或绕过服务的系统调用。既有内部读取和暂不能无损迁移的调用保留原实现，由 [历史清单](scripts/legacy_plugin_environment.json) 限定，移除旧调用时同步删除对应条目，不得借旧入口扩展读取范围。
- 此门禁限于 Core 业务插件的生产库代码。Bootstrap、SDK、独立程序（含 launcher 和 updater）、编译期宏、构建脚本、测试夹具及子进程参数 `Command::env*` 不在范围内。提交前运行 `python -B scripts/check_plugin_boundaries.py`，并验证新增声明、未注册读取和越权写入的行为。

## 日志

- 日志只记其他手段表达不了的诊断信息。级别按 OTel severity；正文是固定的一句话，变化的值放进属性。
- 密钥、令牌、提示词、模型响应、文件内容、工具参数与输出、HTTP URI 与正文、本机绝对路径不得写进日志或操作记录的属性。详细约定见[日志最佳实践](docs/logging-best-practices.md)。

## Rust 测试

- 测试用例和测试辅助文件统一放在各 crate 与 `src/` 同级的 `tests/`。`src/` 禁止放置 `tests.rs`、`tests/` 子目录、独立测试辅助文件及内联测试用例。
- 单元测试放在 `tests/unit/`，按源模块的相对路径组织。需要访问私有接口时，在所属源模块用 `#[cfg(test)]` 和 `#[path = "..."]` 声明入口。必须与生产类型定义同址的测试钩子也使用 `#[cfg(test)]`。
- 集成测试通过公开接口验证，入口位于 `tests/<snake_case>.rs`。共享辅助模块和夹具分别放在 `tests/support/`、`tests/fixtures/`。
- 使用 `python -B scripts/check_test_layout.py` 检查文件布局。详细约定见[工程质量设计](docs/engineering-quality.md#测试文件组织)。
