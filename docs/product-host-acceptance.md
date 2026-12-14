# 独立产品宿主验收

## 本机夹具（F01）

在 Core 根目录生成到新目录，记录 `git rev-parse HEAD`。在生成目录执行 `cargo generate-lockfile` 和 `cargo metadata --no-deps --format-version 1`，核对 `workspace_root` 指向生成目录。

```powershell
python -B scripts/scaffold_product_workspace.py --self-test
python -B scripts/scaffold_product_workspace.py --help
python -B scripts/scaffold_product_workspace.py contracts/product-definitions/codeagent.blue.toml tmp/bootstrap-acceptance/F01/product --core-bootstrap crates/core/bootstrap
```

生成入口的 `--no-default-features` 走默认装配，追加 `--features plugin_model_providers` 接入回环模型。替换场景可复制生成工作区，用 `crates/core/bootstrap/examples/product_host.rs` 覆盖生成入口，并把该示例直接使用的 `codeagent-plugin-session-controller`、`codeagent-plugin-configuration-and-feature-flags`、`cordis-rs`、`core-contracts` 加入产品依赖。路径与 Git URL 使用 Core 清单中相同的来源。重新生成产品锁文件。该替换夹具重挂输入历史服务并额外发布标记服务，允许同时观察两条接线。

## 固定发布输入（F06）

```powershell
python -B scripts/scaffold_product_workspace.py contracts/product-definitions/codeagent.blue.toml tmp/bootstrap-acceptance/F06/release --fixed-git
```

`--fixed-git` 将 Bootstrap 和插件依赖写为 Git URL + 完整提交 SHA。目录内实现取 `sources.agent_core`，替代包取 `sources.enterprise_plugins`。Contracts 和 Cordis 仍由所选 Core 和插件清单传递引入。用生成的锁文件核对它们的实际提交与产品定义一致，出现偏差时应先修正发布输入或锁文件，再发布。蓝区定义是示例，正式验收应填写可访问的集成提交。

在发布工作区执行 `cargo generate-lockfile` 和 `cargo metadata --locked --format-version 1`。核对产品 workspace root、直接依赖 Git revision 和所有解析来源。将产品工作区输入（包括 `Cargo.lock`）复制到新的隔离目录，核对本地包均位于复制目录下，执行 `cargo build --release --locked`。保留锁文件、来源记录和复制后构建日志。

## 制品与对比（F02、F03、F07）

- F02 在 B04、B05 和 F06 到位后执行。默认与定制分别运行 `cargo build --release --locked` 和同参数的 `cargo tree --locked`，为每组保存独立制品、构建参数、SHA-256 和日志。直接运行制品，使用隔离数据目录、回环端口和测试凭据。观察就绪、定制能力和替换服务，触发正常关停并检查退出码和端口释放。
- F03 收齐 A03 和 F02 后，在相同 Core、传递契约、配置与初始数据下运行两宿主。复用 A03 探针比较插件、实现、路由、挂载与就绪、退役及错误与退出类别。保存两侧规范化结果以及追加、替换、feature 开关对应的差异。
- F07 收齐 B06 后分别留存默认、追加、替换和可选实现关闭的参数、构建图、运行计划和探测结果。用 `cargo tree --locked -i <package>` 追踪残留共享依赖，用 B02 工厂计数验证替换只执行选中的实现。`scripts/generate_product_manifest.py` 提供产品 ID、发布区、插件 ID、Schema hash 和声明来源。验收还需补齐实际解析版本、构建报告、制品 SHA-256 和 SBOM，并与运行探针对照。当前未发现产品专用 SBOM 生成入口。

## 集成输入

- B04/B05 需要公开的装配请求与运行句柄，支持指定数据目录、配置、回环监听地址，返回实际地址和就绪状态，并支持观测类型化失败、等待正常关停。
- B06 需要可关闭的可选实现与 Cargo 依赖、装配槽位的映射，以及 B02 的替换工厂计数。默认入口继续使用 A03 验收集合。
- A03 需要能复用到产品宿主的探针协议和采集入口，覆盖插件、路由、顺序、错误类别和退出状态。
