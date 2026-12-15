# 产品仓脚手架

`scripts/scaffold_product_workspace.py` 把一份已通过校验的产品定义落成产品仓骨架。生成前复用 `check_product_definition.py` 的校验逻辑；定义无效时不会写入目标目录。

## 用法

```sh
python -B scripts/scaffold_product_workspace.py contracts/product-definitions/codeagent.blue.toml path/to/product --core-bootstrap path/to/agentcore/crates/core/bootstrap
python -B scripts/scaffold_product_workspace.py --self-test [--core-bootstrap path/to/agentcore/crates/core/bootstrap]
```

目标目录必须不存在或为空；非空目录会被拒绝。`--core-bootstrap` 必须指向包含 `package.name = "core-bootstrap"` 的 crate 目录，脚本据此推导 AgentCore 根目录并写入绝对路径依赖。未提供时仍会写出带占位注释的骨架，但生成以退出码 `2` 结束；删除该骨架或换一个空目标后，补参数重新生成。

## 生成结构

```text
<ProductRepository>/
├── Cargo.toml                              # Workspace 与 [workspace.metadata.product]
├── products/<product.id>.toml               # 产品定义原样副本
├── crates/product-bootstrap/
│   ├── Cargo.toml                          # 产品包、路径依赖、插件 optional 依赖与 [features]
│   └── src/main.rs                         # HostAssembly 装配、feature 条件编译示例与退出信号
├── README.md                                # 构建顺序、默认二进制关系与限制
└── .gitignore                               # /target 与 /dist
```

`Cargo.toml` 的 `[workspace.metadata.product]` 写入产品 ID、发布区和默认 Profile。生成的文本文件使用 LF 换行并以换行结尾；产品定义按字节原样复制，其中的 `product.schema_hash` 必须与产品仓校验时使用的 AgentCore 检出一致。

## 插件依赖与 feature

给出 `--core-bootstrap` 时，脚本从 `<root>/crates/core/bootstrap` 推导 AgentCore 根目录，并为产品定义中每个启用的插件在 `crates/product-bootstrap/Cargo.toml` 声明 optional 依赖：

```toml
<crate> = { package = "<插件包名>", path = "<AgentCore 根>/<插件 directory>", optional = true }
```

`package` 与 `directory` 取自 `contracts/core-plugins.json`；清单中 `package` 为空的预留槽位不声明依赖，并在注释中说明。`[features]` 直接复用 `generate_product_features.py` 的生成逻辑写入完整内容：`default` 列出全部启用插件的 feature，每个 `plugin_<plugin_id>` 的值为 `["dep:<crate>"]`。

未给出 `--core-bootstrap` 时保持占位行为：`core-bootstrap` 依赖只写注释，`[features]` 不生成插件条目。

`src/main.rs` 包含条件编译示例：启用 `plugin_model_providers` 时，通过 `HostAssembly::with_post_assembly` 追加 `codeagent-plugin-model-providers` 的 `LoopbackModelPlugin`。追加其他插件时，按同样方式在对应的 `#[cfg(feature = "plugin_<plugin_id>")]` 分支中挂载；默认装配已经挂载的插件不要重复追加。

开发构建使用上述路径依赖。发布构建必须把 `core-bootstrap` 与插件路径依赖替换为产品定义锁定的 git 提交或内部 Registry 版本，再执行构建。

## 退出码

| 退出码 | 含义 |
|---|---|
| `0` | 骨架已生成，或 `--self-test` 的全部预期成立 |
| `1` | 产品定义无效，或 `--self-test` 的预期不成立 |
| `2` | 参数错误、文件无法读取、目标目录非空、`--core-bootstrap` 缺失或无效，或 `--self-test` 遇到输入错误 |

## 生成后

1. 校验产品定义。
2. 确认脚手架生成的 optional 依赖与 `[features]`；产品定义变更后重新生成脚手架，或按 `generate_product_features.py` 的输出同步 feature 与依赖。
3. 生成产品插件清单。
4. 构建产品入口。

详细命令见生成仓库的 `README.md`。`--self-test` 会在系统临时目录生成骨架，检查 optional 依赖与 feature 的数量和对应关系，并执行 `cargo metadata --locked --offline --no-deps` 验证清单可解析。
