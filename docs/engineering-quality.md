# CodeAgent 工程质量

## 测试策略

### 测试层级

首版测试基于 Rust 原生测试和 Tokio 测试，使用 testcontainers 提供可重复的外部依赖环境，并通过故障注入验证崩溃、超时、取消、存储失败和未知副作用恢复。

Testcontainers 专项将仓库内的静态模型夹具构建为 `scratch` 镜像。容器端口由 Docker 分配并发布到宿主回环地址。测试通过生产回环模型 Provider 验证完整流的助手正文及持久事件，并验证缺少结束帧的流只产生失败事实。Linux CI 启用 `container-tests` 功能，显式执行该专项并作为发布构建的前置门禁。普通开发构建不加载容器测试依赖。

| 层级 | 覆盖内容 |
|---|---|
| 契约测试 | Service、Event、Plugin、Worker 和客户端消息 |
| 单元测试 | 状态迁移、预算、权限、Schema 和错误分类 |
| Runtime 测试 | Fiber 生命周期、依赖收敛、资源清理和 Event Scope |
| 集成测试 | SQLite、Provider、Tool、Executor 和恢复流程 |
| 协议测试 | Protobuf/gRPC、WebSocket、SSE 和游标续传 |
| 故障注入 | Worker 崩溃、超时、取消、存储失败和未知副作用 |
| 兼容性测试 | 插件版本、数据 Schema、客户端 API 和事件版本 |

### 测试文件组织

| 套件 | 入口 | 共享代码与夹具 |
|---|---|---|
| Rust 单元测试 | 与 `src/` 同级的 `tests/unit/`，按源模块的相对路径组织 `tests.rs` 和场景子模块 | 需要访问私有接口时，由源模块使用 `#[cfg(test)]` 与 `#[path = "..."]` 声明测试入口 |
| Rust 集成测试 | 每个 crate 的 `tests/<snake_case>.rs` | 场景子模块与入口同名，跨套件代码放入 `tests/support/`，数据或独立夹具程序放入 `tests/fixtures/` |
| Web | `clients/web/tests/<kebab-case>.test.mjs`，通过 Node.js test runner 运行 | 共享代码放入 `tests/support/`，所需文件或程序放入 `tests/fixtures/` |
| Python | `scripts/tests/`、`contracts/proto/tests/`、`contracts/schemas/tests/` 的 `test_<snake_case>.py`，通过 unittest discover 运行 | 测试辅助模块及发行门禁夹具放入各套件的 `support/`、`fixtures/` |

测试用例及独立辅助文件统一放在 `tests/`。`src/` 保留条件编译的测试入口及必须与生产类型定义同址的测试钩子。例如，`src/feature.rs` 的单元测试放在 `tests/unit/feature/tests.rs`，入口在源模块中声明路径 `../tests/unit/feature/tests.rs`。通过公开接口验证的用例使用 Cargo 集成测试。

本地运行 `python -B scripts/check_test_layout.py` 可核对工作区测试文件的目录和命名，CI 在格式门禁执行同一检查。

本地运行 `python -B scripts/check_plugin_boundaries.py` 可核对生产依赖方向和 Cordis 适配入口，包含平台专属依赖。业务插件与公共契约的具体归属见[插件目录与依赖边界](plugin-boundaries.md)。

存储基础设施使用 `cargo test -p codeagent-plugin-storage --all-targets --locked` 验证。`tests/plugin.rs` 通过真实 Cordis 代次验证三个介质的发布、读写、退役和旧引用失效；`tests/storage_process.rs` 使用子进程验证普通文件完整覆盖、JSONL 独占以及 SQLite 共用数据库。

存储专项的 `resources.rs` 覆盖多目录、打开配额回收和非法路径无副作用；`db/cases.rs` 覆盖业务表声明、值、查询与结果预算，`db/concurrency.rs` 覆盖普通写入、组合事务和关闭顺序，`db/upsert.rs` 覆盖按主键新增或更新、联合主键、唯一约束、预算和组合回滚。阶段故障和 SQLite 同步故障使用测试侧故障注入验证，不向生产接口暴露故障开关。

本轮只在 Windows 执行实机验收；Linux 和 macOS 的平台实现参与编译边界与源码审查，但在取得对应环境前不声明实机通过。File、JSONL 的真实磁盘故障演练后补，本轮自动化阶段故障回归不等同于真实断电或文件系统同步故障验收。

运行包含 Criterion benchmark 的 `cargo test --workspace --all-targets --locked` 时，为本次命令设置绝对 `CRITERION_HOME`（通常为当前工作区的 `target/criterion`）。Criterion 未取得显式输出目录时会派生 `cargo metadata`，在外层 Cargo 持有包缓存锁时可能相互等待；CI 的 workspace 测试步骤也显式设置该目录。本机大工作区构建使用 `-j 2` 与仓库资源预算对齐，避免并行编译和链接耗尽 Windows 提交内存；这不减少测试目标或用例。

### 必测场景

- 同一幂等键重复提交 Turn。
- 消费端断线后从快照和游标恢复。
- 工具执行完成但结果提交前进程崩溃。
- 蓝绿升级期间活动 Turn 固定旧版本，后续 Turn 选用新路由。
- 最小 Kernel 只注入测试模型即可完成纯文本 Turn。挂载能力插件后验证单选替换、组合顺序和可选能力缺失。
- `KernelPlugin`、`PluginManagerPlugin` 与宿主直接挂载。验证必需依赖未就绪、停用排空、实例故障与代次清理。
- 自研运行时测试覆盖生命周期、Service 依赖收敛、Event 作用域、资源所有权与取消。
- Worker 崩溃后不重复执行未知副作用。
- SQLite 恢复后事件序号和调用账本保持一致。


## 日志规范

日志的写法见[日志最佳实践](logging-best-practices.md)。


## CI 质量门禁

上述目标运行时和插件用例随迁移加入发布验收。现有 CI 继续验证当前生产路径，迁移后以相同的业务契约覆盖旧有行为。

### 检查阶段

```text
格式检查 → 编译 → 单元测试 → 契约测试
→ SQLite 迁移测试 → 协议测试 → 安全扫描
→ 依赖漏洞检查 → 诊断包和发布包校验
```

CI 按层级并行执行。格式和编译属于快速门禁，契约、单元和协议测试并行执行，迁移恢复、故障注入和发布包校验作为后续门禁。任一关键阶段失败立即阻断后续发布流程。

Linux 与 macOS 使用独立的原生 Worker 门禁。门禁分别执行运行时隔离检查以及从签名 ZIP 安装、启动、调用到停机回收的真实进程用例。Linux 运行器安装系统包 `bubblewrap`，macOS 使用系统 Seatbelt。Windows 的签名 Worker 用例由工作区测试执行。系统服务注册和带登录会话的系统凭据库仍需在对应平台的实际用户会话验证。

Linux 工作区检查同时启动本机服务二进制与 Chromium，验证浏览器认证、审批续跑、事件、导出和排空。协议门禁安装 `protoc`，执行协议编译校验和 JSON Schema 测试。

### 发布阻断条件

- 编译失败
- 公共契约测试失败
- SQLite 迁移或恢复测试失败
- Protobuf/gRPC、WebSocket 或 SSE Envelope 不兼容
- 高危依赖漏洞
- 插件签名或 Manifest 校验失败
- 关键故障注入场景失败

### 产物

CI 生成服务端安装包、签名 ZIP 插件包、Schema Registry、迁移脚本、诊断信息和测试报告。

外部插件发布时归档精确的签名 ZIP、认证报告、独立评审签名和回执。插件发布流程对实际目标系统和待发布 ZIP 重验认证。原报告与核验环境须可复现，运行时或锁定依赖变化时重新执行目标系统测试。


## 依赖治理

### 依赖范围

依赖分为 Rust 编译依赖、运行时依赖、动态插件依赖和外部系统依赖。每类依赖都需要记录版本范围、来源、许可证、用途和故障影响。

### 审核规则

- `core-contracts` 使用最少依赖。
- 安全、序列化、数据库、协议和运行时依赖需要锁定版本。
- 动态插件依赖不能改变服务端核心依赖。
- 发布前扫描依赖漏洞和许可证。
- 运行时外部依赖故障必须有超时和降级策略。

发行工作流先按 `Cargo.lock` 扫描 Rust 依赖，再运行各平台打包验证。RustSec 扫描器固定版本，使用本次拉取的公告数据库。CVSS 7.0 及以上阻断打包。4.0 至 6.9 的中危漏洞和缺少 CVSS 的公告进入人工评估记录，评估影响、利用条件及修复计划。扫描失败或许可证数据未覆盖完整的外部锁定依赖时，工作流停止打包。

许可证报告记录每个外部 Rust 依赖的名称、版本、来源和许可证声明，只提供文件或没有许可证声明的条目进入人工复核。当前文档尚未定义许可证允许名单，具体许可证由发布评审确认。门禁成功或发现阻断项时归档 `dependency-review.json`，报告记录 `Cargo.lock` 摘要、RustSec 公告提交、漏洞结果和许可证清单。独立发布的动态插件与外部系统依赖沿用各自的交付评审。

### 依赖升级

依赖升级先在测试环境验证编译、契约、恢复和性能，再进入发布候选。插件依赖、WASM Runtime 和 Worker 基础镜像变化需要重新认证。高危漏洞阻止发布，必须升级或形成明确的临时处置记录。中危漏洞记录并评估影响、利用条件和修复计划。影响公共契约的依赖升级需要更新兼容性记录。


## 发布文档与兼容记录

发布时记录随代码维护的 API 版本、Manifest Schema、Protobuf Schema 和 SQLite 迁移。公共行为变化时，更新本仓示例、生成的参考资料及兼容性记录。设计规格由独立的设计仓维护。 [CodeAgentDesign](https://atomgit.com/rit-cac/CodeAgentDesign/blob/main/README.md)
