# 独立产品宿主验收

## 本机夹具（F01）

在 Core 根目录生成到新目录，记录 `git rev-parse HEAD`。在生成目录执行 `cargo generate-lockfile` 和 `cargo metadata --no-deps --format-version 1`，核对 `workspace_root` 指向生成目录。

```powershell
python -B scripts/scaffold_product_workspace.py --self-test
python -B scripts/scaffold_product_workspace.py --help
python -B scripts/scaffold_product_workspace.py contracts/product-definitions/codeagent.blue.toml tmp/bootstrap-acceptance/F01/product --core-bootstrap crates/core/bootstrap
```

生成入口默认保留 LSP，追加 `--features plugin_model_providers` 接入回环模型。用 `--no-default-features` 验证 LSP 裁剪。替换场景使用下文的独立 Skill 夹具。

## 固定发布输入（F06）

```powershell
python -B scripts/scaffold_product_workspace.py contracts/product-definitions/codeagent.blue.toml tmp/bootstrap-acceptance/F06/release --fixed-git
```

`--fixed-git` 将 Bootstrap 和插件依赖写为 Git URL + 完整提交 SHA。目录内实现取 `sources.agent_core`，替代包取 `sources.enterprise_plugins`。Contracts 和 Cordis 仍由所选 Core 和插件清单传递引入。用生成的锁文件核对它们的实际提交与产品定义一致，出现偏差时应先修正发布输入或锁文件，再发布。蓝区定义是示例，正式验收应填写可访问的集成提交。

在发布工作区执行 `cargo generate-lockfile` 和 `cargo metadata --locked --format-version 1`。核对产品 workspace root、直接依赖 Git revision 和所有解析来源。将产品工作区输入（包括 `Cargo.lock`）复制到新的隔离目录，核对本地包均位于复制目录下，执行 `cargo build --release --locked`。保留锁文件、来源记录和复制后构建日志。

如果新生成的锁文件将 Contracts 或 Cordis 解析到不同的提交，可用 `cargo update -p core-contracts --precise <声明提交>` 或 `cargo update -p cordis-rs --precise <声明提交>` 对齐，再检查锁文件中同源包的提交。若 Core 发布地址不可访问，可以用命令级 Git URL 重定向从包含同一提交的本机仓库获取，单独保存重定向配置和上游错误，标记为本地镜像验证。

## 制品与对比（F02、F03、F07）

- F02 在 B04、B05 和 F06 到位后执行。默认与定制分别运行 `cargo build --release --locked` 和同参数的 `cargo tree --locked`，为每组保存独立制品、构建参数、SHA-256 和日志。直接运行制品，使用隔离数据目录、回环端口和测试凭据。观察就绪、定制能力和替换服务，触发正常关停并检查退出码和端口释放。
- F03 收齐 A03 和 F02 后，在相同 Core、传递契约、配置与初始数据下运行两宿主。复用 A03 探针比较插件、实现、路由、挂载与就绪、退役及错误与退出类别。保存两侧规范化结果以及追加、替换、feature 开关对应的差异。
- F07 收齐 B06 后分别留存默认、追加、替换和可选实现关闭的参数、构建图、运行计划和探测结果。用 `cargo tree --locked -i <package>` 追踪残留共享依赖，用 B02 工厂计数验证替换只执行选中的实现。`scripts/generate_product_manifest.py` 提供产品 ID、发布区、插件 ID、Schema hash 和声明来源。将声明清单、实际解析图和对应制品交给下述生成器，并将报告与运行探针对照。

### 发布 SBOM 与构建报告

每个构建变体和制品分别生成一份报告。用构建时的工作区、锁文件、目标和 feature 参数采集完整 Cargo metadata。下例假设已设置 `$productCargoToml`、`$productCargoLock`、`$targetTriple`、`$artifactPath` 和已存在的证据父目录 `$evidence`。制品使用该变体已经构建完成的文件。

```powershell
cargo metadata --locked --format-version 1 --manifest-path $productCargoToml `
  --filter-platform $targetTriple --no-default-features --features plugin_model_providers |
  Set-Content -Encoding utf8 "$evidence/metadata.json"
if ($LASTEXITCODE -ne 0) { throw 'Cargo metadata failed' }
python -B scripts/generate_product_manifest.py contracts/product-definitions/codeagent.blue.toml `
  --output "$evidence/product-manifest.json"
if ($LASTEXITCODE -ne 0) { throw 'Product manifest generation failed' }
python -B scripts/generate_product_build_report.py --metadata "$evidence/metadata.json" `
  --lock $productCargoLock --manifest "$evidence/product-manifest.json" `
  --package product-bootstrap --target $targetTriple --artifact-id codeagent-core `
  --artifact $artifactPath --output "$evidence/core-report" `
  --build-command "cargo build --release --locked --target $targetTriple --no-default-features --features plugin_model_providers -p product-bootstrap"
```

`--output` 使用父目录下的新目录。`--artifact-id` 对应产品声明的制品 ID，可以与平台上的文件名不同。`--build-command` 填写实际运行的构建命令。生成器校验可达包的名称、版本和来源与 `Cargo.lock` 匹配，拒绝工作区外的本地依赖。它仅使用输入文件，运行自测可用 `python -B scripts/generate_product_build_report.py --self-test`。

- `sbom.json` 使用版本化的 CodeAgent JSON 格式。范围为所选产品工作区包通过普通和构建依赖可达的 Cargo 包，包含版本、来源、许可、锁文件校验值、解析 feature 和依赖边。纯开发依赖排除在外。Cargo metadata 中的 feature 是解析图级别的集合，可能受其他工作区成员或 resolver 的 feature 合并影响。原生或系统依赖、精确编译单元、最终链接内容和运行时插件都需要独立证据。
- `build-report.json` 记录产品 ID、发布区、Schema hash、插件声明按包名关联到的解析组件、目标、构建命令、制品大小及 SHA-256，以及 metadata、锁文件、声明清单和 SBOM 的 SHA-256。空匹配表示解析子图中找不到同名包。发布验收须用运行探针确认实际选中和挂载的实现。构建命令与目标由调用方提供，哈希用于绑定输入文件和输出证据。

#### F07 本地 Core 夹具

给报告命令追加 `--local-core-root $coreCheckout`，其中 `$coreCheckout` 是提供路径依赖的 Core Git 工作树根目录。使用已有制品对应的锁文件和 feature 参数采集 metadata。生成器只额外允许解析后位于该目录内的本地依赖，并在报告中写入 `local_fixture: true`、规范化根路径和生成报告时的完整 Git `HEAD` 提交号。SBOM 中的这些组件使用 `local-core:` 相对路径标识。用制品构建记录核对提交号后再将报告纳入 F07 证据。固定 Git 发布流程省略该选项，默认拒绝工作区外的本地依赖。

### F07 独立 Skill 替换夹具

在 Core 检出根目录运行以下命令。首次生成锁文件时以该检出的 `Cargo.lock` 为种子，解析独立产品后保留生成的锁文件、Core 提交号和构建命令。复现时复用这份产品锁文件。

```powershell
$fixture = 'tmp/bootstrap-acceptance/F07/skill-replacement'
python -B scripts/scaffold_product_workspace.py contracts/product-definitions/codeagent.blue.toml `
  "$fixture/product" --core-bootstrap crates/core/bootstrap --f07-skill-replacement
Copy-Item Cargo.lock "$fixture/product/Cargo.lock"
$env:CARGO_TARGET_DIR = Join-Path (Resolve-Path $fixture) 'target'
cargo metadata --format-version 1 --manifest-path "$fixture/product/Cargo.toml" --no-default-features `
  > "$fixture/initial-metadata.json"
cargo build --release --locked --manifest-path "$fixture/product/Cargo.toml" --no-default-features `
  --bin codeagent-f07-skill-replacement
$probe = Join-Path $env:CARGO_TARGET_DIR 'release/codeagent-f07-skill-replacement.exe'
& $probe --default
& $probe
```

被替换的槽位是技能插件在运行时的 ID，也就是它发布的服务名 `codeagent.skill.catalog`（`SkillCatalogService::NAME`）；产品宿主用 `with_replacement(SkillCatalogService::NAME, ..)` 选择替代实现。这是对技能插件的整体替换：技能目录、技能接口、`/<skillname>` 斜杠命令，以及模型加载技能和命令所用的 `Skill`、`skill_search` 工具都由替代实现决定是否提供。命令目录（`codeagent.command.catalog`）默认也由技能插件在同一个插件里提供，所以替换之后命令目录、命令接口、`/<name>` 斜杠命令、`commands` 类型的重载和命令定义的钩子同样由替代实现决定是否提供；替代实现不提供时，本进程没有命令目录，命令接口返回 503。两个进程分别在独立临时数据目录和回环端口上启动。夹具在监听就绪后读取原生插件快照，校验该槽位只有一条 Active 记录。`--default` 应观测到 `default_entries=1 replacement_entries=0 replacement_applies=0`，替换运行应观测到 `default_entries=0 replacement_entries=1 replacement_applies=1`。两个进程均须打印 `shutdown=ok` 并退出 0。计数针对替代实现的 `apply`，快照用于核对默认实现的挂载情况。替代插件用于验证装配选择，不提供真实的技能目录。

## 集成输入

- B04/B05 需要公开的装配请求与运行句柄，支持指定数据目录、配置、回环监听地址，返回实际地址和就绪状态，并支持观测类型化失败、等待正常关停。
- B06 需要可关闭的可选实现与 Cargo 依赖、装配槽位的映射，以及 B02 的替换工厂计数。默认入口继续使用 A03 验收集合。
- A03 需要能复用到产品宿主的探针协议和采集入口，覆盖插件、路由、顺序、错误类别和退出状态。

### F03 release observation tools

Run `python -B scripts/observe_bootstrap_static_routes.py PORT paths.json` while each release host is ready. Supply the same JSON array of concrete paths (including deterministic substitutions for any route parameters) to each host. The probe uses loopback OPTIONS and records the Allow methods or an empty array for 404. Responses without a conclusive method inventory fail the probe. Save the original route manifest with the observations. This measures the supplied paths and does not discover unlisted routes.

Build an observation for each host using the A03 `plugins`, `routes`, and `scenarios` fields. For release comparison, add the probe output as `static_routes`. Record the ordered `scenarios.normal.events` array as `{"phase":"mount|ready|retire","plugin":"<id>"}` entries from that host's lifecycle observer. Use the same IDs as the `plugins` inventory. Record the process `exit_code` for `normal`, `startup_failure`, `missing_dependency`, and `shutdown_failure`, along with each scenario's typed error and terminal state. Use fresh captures for each release. A03 in-process traces can validate the protocol separately.

Run `python -B scripts/compare_bootstrap_hosts.py --release --normalized-dir NEW_DIR reference.json candidate.json`. Status 0 indicates parity, 1 indicates differences, and 2 indicates incomplete or invalid evidence. Normalized files retain each host's observed lifecycle order. The verdict enforces dependency order and allows independent plugins to order differently. For intentional product changes, use the JSON diff to review the difference against the product declaration.

For scaffolded product binaries, `scripts/capture_bootstrap_release.py` accepts the reference and candidate executables, the path manifest, a new output directory, and `--bearer-env NAME`. It records hashes and per-scenario process logs. Pass `--reference-core-revision` and `--candidate-core-revision` from the respective build records. The runner exercises normal stop, an occupied listener returning `Open(AddrInUse)`, an absent provider returning `Plan(MissingProvider)`, and failed shutdown status publication. Run `python -B scripts/compare_bootstrap_hosts.py --release --capture OUTPUT/capture.json --normalized-dir NEW_DIR` to compare both live readiness inventories and process outcomes. The runtime HTTP registry reports active method and path templates with owner, operation and auth metadata. Cordis supplies the active tracked plan entries, committed dependency declarations and published service ownership. Providers within the tracked plan are joined to the IDs used by the lifecycle trace. The readiness observer also reports direct Axum method and path templates from the assembled listener, including implicit HEAD for GET. The release comparator requires this runtime inventory from both hosts. The supplied OPTIONS manifest remains a supplemental wire check. It requires an identical full Core revision, distinct artifact hashes and execution IDs, and default and custom roles in that order. Compare the capture hashes and revision declarations with the two build records. The capture command sets `CODEAGENT_BOOTSTRAP_ACCEPTANCE_TRACE=1` on its child processes. Instrumented Core builds emit `bootstrap-acceptance` JSON records for tracked built-in mounts, observed Active states, and completed explicit retirements. Compare these records with the release plugin inventory and investigate any gaps before claiming lifecycle parity.
