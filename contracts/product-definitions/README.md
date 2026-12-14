# 产品定义

产品定义是产品仓的编译期装配输入，描述产品身份、发布区、依赖锁定、制品和启用的插件集合。它不是运行时配置，也不参与插件挂载顺序计算。本目录落实 `bootstrap.md` 第 5 章与 `CodeAgent-code-view.md`「产品仓库的最小构成」中的产品定义部分。

## 文件

- `codeagent.blue.toml`：CodeAgent 蓝区示例，启用一组真实已交付插件。
- `fixtures/invalid-duplicate-plugin.toml`：重复 `plugin_id` 的反例，供 `--self-test` 使用。
- `fixtures/invalid-schema-hash.toml`：`product.schema_hash` 与仓库摘要不一致的反例，供 `--self-test` 使用。
- `../../scripts/check_product_definition.py`：格式与插件清单校验脚本。
- `../../scripts/product_schema_hash.py`：Schema hash 计算与打印脚本。

## 格式

```toml
[product]
id = "codeagent"
release_zone = "blue"
default_profile = "mvp"
schema_hash = "<64 位小写十六进制>"
artifacts = ["codeagent-core", "codeagent-tui", "codeagent-desktop"]
release_channel = "internal"

[sources]
agent_core = "git+ssh://git@gitcode.com/rit-cac/CodeAgent.git#<commit>"
agent_contracts = "git+ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git#<commit>"
agent_cordis = "git+ssh://git@gitcode.com/rit-cac/CodeAgent-Cordis.git#<commit>"
enterprise_plugins = "git+ssh://git@gitcode.com/rit-cac/CodeAgent.git#<commit>"

[[plugins]]
plugin_id = "http_server"
implementation = "codeagent-plugin-http-server"

[[plugins]]
plugin_id = "storage"
implementation = "codeagent-plugin-storage"
```

### 字段

| 路径 | 类型 | 必填 | 约束 |
|---|---|---|---|
| `product.id` | string | 是 | 产品 ID，非空 |
| `product.release_zone` | string | 是 | 只能是 `blue` 或 `green` |
| `product.default_profile` | string | 是 | 默认运行 Profile，非空 |
| `product.schema_hash` | string | 是 | 必须等于按「Schema hash」口径计算的仓库摘要 |
| `product.artifacts` | string[] | 是 | 制品名称列表，至少一项且不得重复 |
| `product.release_channel` | string | 是 | 发布渠道，非空 |
| `sources.agent_core` | string | 是 | AgentCore 的锁定版本 |
| `sources.agent_contracts` | string | 是 | AgentContracts 的锁定版本 |
| `sources.agent_cordis` | string | 是 | AgentCordis 的锁定版本 |
| `sources.enterprise_plugins` | string | 是 | 企业插件仓的锁定版本 |
| `plugins[i].plugin_id` | string | 是 | 必须存在于 `contracts/core-plugins.json`，且 `delivery` 不是 `reserved` |
| `plugins[i].implementation` | string | 是 | 选中的实现 crate 包名，非空 |
| `plugins[i].replaces` | string | 否 | 被替换的默认实现包名；存在时必须与清单中该插件的 `package` 一致，且不得与 `implementation` 相同 |

锁定版本可以是 `git+ssh://...#<commit>` 形式的 Git 提交，或内部 Registry 的精确版本。发布构建不得使用未锁定的分支或路径依赖。

同一 `plugin_id` 在一个产品内只能出现一次。企业实现替换默认实现时，`plugin_id` 仍使用逻辑插件 ID，`implementation` 指向企业实现 crate，`replaces` 指向被替换的默认包。

核心必需插件为 `http_server`、`storage`、`configuration_and_feature_flags`，缺失即校验失败。插件数组顺序不代表挂载顺序；挂载顺序由插件声明的 `provides` 与 `requires` 计算。

### Schema hash

`product.schema_hash` 锁定当前检出中 `contracts/schemas/` 与 Core 插件清单 SSOT 的精确内容。计算口径：

1. 递归列出 `contracts/schemas/` 下的全部普通文件，按相对 `contracts/schemas/` 的 POSIX 路径字符串升序排序。
2. 每个文件先把字节中的 CRLF 归一为 LF，再取 SHA-256 小写十六进制，生成一行 `<相对路径>\t<摘要>\n`。
3. 追加一行 `contracts/core-plugins.json\t<ssot.sha256>\n`，摘要取 Core 插件清单 `ssot.sha256` 的原值。
4. 对全部行按 UTF-8 编码后的字节序列取 SHA-256，小写十六进制即 Schema hash。

CRLF 归一保证 Windows（`core.autocrlf=true`）与 Linux 检出得到相同摘要；在 LF 检出上归一前后的字节一致。路径与摘要之间使用制表符。当前取值以 `python -B scripts/product_schema_hash.py` 的输出为准；任何 Schema 文件或 `contracts/core-plugins.json` 的 `ssot.sha256` 变化后，都必须同步更新产品定义中的该字段。

## 校验规则

1. 必填字段齐全且类型正确，字符串不得为空。
2. `product.schema_hash` 必须与按「Schema hash」口径计算的仓库摘要一致；不一致时报错并给出期望值。
3. `release_zone` 只能是 `blue` 或 `green`。
4. 每个 `plugin_id` 必须存在于 Core 插件清单，且 `delivery` 不是 `reserved`。
5. 同一 `plugin_id` 只能出现一次；`implementation` 与 `replaces` 不得为空。
6. 启用的插件必须包含全部核心必需插件。
7. `replaces` 存在时必须匹配清单中的默认实现包，且不能与 `implementation` 相同。

## 用法

```sh
python -B scripts/product_schema_hash.py
python -B scripts/check_product_definition.py contracts/product-definitions/codeagent.blue.toml
python -B scripts/check_product_definition.py --self-test
python -B scripts/check_product_definition.py path/to/product.toml --catalog path/to/core-plugins.json
```

退出码：

| 退出码 | 含义 |
|---|---|
| `0` | 定义有效，或 `--self-test` 的全部预期成立 |
| `1` | 定义无效，或 `--self-test` 的预期不成立 |
| `2` | 参数错误、文件无法读取、TOML/JSON 无法解析或插件清单结构非法 |

## 示例说明

`codeagent.blue.toml` 启用 29 个真实已交付插件，覆盖基础设施、会话与模型、工具、权限和 Agent 运行链路。实际产品应列出自己的完整启用集合；示例中的锁定提交仅用于演示格式，产品仓落地时替换为自己的锁定版本。示例的 `schema_hash` 与当前仓库一致，更新契约后需按校验器给出的期望值同步修改。

`invalid-duplicate-plugin.toml` 除重复 `storage` 外其余字段有效，用于确认重复 `plugin_id` 检测生效。`invalid-schema-hash.toml` 的其余字段有效，仅 `product.schema_hash` 不匹配，用于确认摘要校验与期望值提示生效。

## 边界

脚本校验产品定义、Core 插件清单与 Schema hash 的一致性，不编译 crate，也不读取运行时状态。脚本只检查来源字段非空，不解析 Git 或 Registry 锁定语法；`implementation` 对应的 crate 是否存在由构建阶段验证。未知字段当前忽略。

## 生成产品清单

`../../scripts/generate_product_manifest.py` 读取产品定义与 Core 插件清单，复用 `check_product_definition.py` 的校验逻辑，生成编译期产品清单。校验失败时退出码为 `1`，不会输出清单。

```sh
python -B scripts/generate_product_manifest.py contracts/product-definitions/codeagent.blue.toml
python -B scripts/generate_product_manifest.py contracts/product-definitions/codeagent.blue.toml --output build/codeagent.blue.manifest.json
python -B scripts/generate_product_manifest.py contracts/product-definitions/codeagent.blue.toml --check build/codeagent.blue.manifest.json
python -B scripts/generate_product_manifest.py --self-test
```

清单字段：

| 字段 | 含义 |
|---|---|
| `schema_version` | 清单格式版本，当前为 `1` |
| `schema_hash` | 与产品定义一致的仓库 Schema hash |
| `product` | 产品 ID、发布区、默认 Profile、制品与发布渠道 |
| `sources` | 产品定义中的锁定来源 |
| `plugins` | 启用的插件，顺序与产品定义一致；每项包含 `plugin_id`、`implementation` 与 `replaces` |
| `bill_of_materials` | 最小物料清单：`plugins` 按产品定义顺序列出每个启用插件的 `plugin_id` 与 `implementation`；`sources` 按 `agent_core`、`agent_contracts`、`agent_cordis`、`enterprise_plugins` 顺序列出锁定版本 |
| `generated_from` | 产品定义文件相对仓库根目录的路径 |
| `catalog_revision` | Core 插件清单的 `ssot.revision` |

顶层键顺序固定为 `schema_version`、`schema_hash`、`product`、`sources`、`plugins`、`bill_of_materials`、`generated_from`、`catalog_revision`。`bill_of_materials` 的键顺序固定为 `plugins`、`sources`，其中每个插件项只有 `plugin_id` 与 `implementation`，`sources` 只保留四个锁定仓字段。

`replaces` 在未声明替换时输出为 `null`。`batch` 取自 Core 插件清单中对应插件的 `batch` 字段；当前 `contracts/core-plugins.json` 尚未提供该字段，因此生成的清单省略 `batch`，待清单补充装配分组（A／B／C）后自动带入。

默认输出到标准输出。`--output` 写入文件，`--check` 与现有文件比对，不一致时退出码为 `1` 并提示重新生成。输出键顺序固定并以换行结尾，便于版本管理与 `--check`。退出码与校验脚本一致：`0` 成功，`1` 校验失败或清单过期，`2` 参数或输入文件错误。

## 生成 Cargo feature

`../../scripts/generate_product_features.py` 读取产品定义与 Core 插件清单，复用 `check_product_definition.py` 的校验逻辑，生成产品仓 `Cargo.toml` 可用的 `[features]` 片段。校验失败时退出码为 `1`，不会输出片段。

产品仓脚手架在给出 `--core-bootstrap` 时，直接复用本脚本的 `build_features` 与 `render_features` 逻辑，把完整的 `[features]` 写入 `crates/product-bootstrap/Cargo.toml`，并为每个启用插件声明 optional 依赖。`default` 列出全部启用插件的 feature，每个 `plugin_<plugin_id>` 只启用对应的 `dep:<crate>`；`src/main.rs` 用 `#[cfg(feature = "plugin_model_providers")]` 演示按 feature 追加插件。

```sh
python -B scripts/generate_product_features.py contracts/product-definitions/codeagent.blue.toml
python -B scripts/generate_product_features.py contracts/product-definitions/codeagent.blue.toml --output build/codeagent.blue.features.toml
python -B scripts/generate_product_features.py contracts/product-definitions/codeagent.blue.toml --check build/codeagent.blue.features.toml
python -B scripts/generate_product_features.py --self-test
```

片段结构：

- 顶部注释写明生成来源、产品 ID、发布区与 Core 插件清单的 `ssot.revision`，并提示请勿手工编辑。
- `[features]` 的 `default` 列出产品启用的全部 feature；每个启用的插件对应一个 `plugin_<plugin_id>` feature，值为 `["dep:<implementation 包名转成的 crate 名>"]`，包名中的连字符转为下划线。
- 声明 `replaces` 的条目在 feature 上方生成注释，写明构建时需移除被替换的默认实现依赖。Cargo 没有负向 feature，片段不生成无法工作的 TOML。
- 键顺序固定：`default` 在最前，其余按插件 ID 排序；输出以换行结尾。

开发构建使用脚手架写入的 AgentCore 路径依赖。发布构建必须把 `core-bootstrap` 与插件依赖替换为产品定义 `sources` 中锁定的 git 提交或内部 Registry 版本，不得保留本地路径依赖。

默认输出到标准输出。`--output` 写入文件，`--check` 与现有文件比对，不一致时退出码为 `1` 并提示重新生成。退出码与校验脚本一致：`0` 成功，`1` 校验失败或片段过期，`2` 参数或输入文件错误。
