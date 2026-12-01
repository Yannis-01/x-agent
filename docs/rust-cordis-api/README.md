# Rust Cordis API 与 Tutorial

公开 API 的统一阅读入口是 [index.html](index.html)，包含按用途组织的 API 说明和 [Tutorial](index.html#tutorial)。HTML 可离线阅读，由源码与人工维护的说明生成，不手工编辑。

## 维护输入

| 内容 | 维护位置 |
|---|---|
| Rust 类型和签名 | `crates/cordis/cordis-rs/src`，由 AST 提取 |
| 逐 API 行为、差异与回归入口 | `scripts/cordis_api_audit/build_native_review.py` 的显式规则 |
| 实现审查约束 | 同一规则文件中的 `REVIEWED_NATIVE_SOURCE_TREE`；修改前须检查实现及受影响回归，生成器不会自动更新 |
| 模块导读、作者视图与已确认的固定版本 TS 源码链接 | `scripts/cordis_api_audit/api_reference_content.py` |
| 最小示例 | `crates/cordis/cordis-rs/examples/plugin_author.rs` 的具名片段 |
| 教程 | [rust-cordis-tutorial.md](../rust-cordis-tutorial.md) 及对应可运行 Rust 示例 |
| 已知边界和后续处理 | [工程跟进](../cordis-followups.md) |

源码审查约束由此前已核对的源码迁移而来，只保留一个手工检查点，不保留全量审计表、源码哈希清单或运行结果。新增方法缺少行为规则、实现未经重新审查、遗漏模块、无效 TS 链接或示例都会使生成失败。

## 生成与检查

```powershell
. ./scripts/enter-dev-env.ps1
python -B scripts/cordis_api_audit/build_api_reference.py
python -B scripts/cordis_api_audit/build_api_reference.py --check
python -B -m unittest discover -s scripts/tests -p 'test_cordis_*.py'
```

生成器每次从源码重新提取 AST，应用既有行为审查规则，再生成 HTML。默认中间文件写入忽略目录下的临时工作目录，完成后清理；无需预先保存任何审计 JSON。

诊断时可指定 `--work-dir tmp/cordis-api`，保留临时的 `ast.json` 和 `reviewed-api.json`。CI 可上传该目录为制品；这些中间文件不入库。仓库只保留阅读入口 HTML、教程、生成器源码和人工维护的说明。

## 验证可运行示例

```powershell
cargo run --locked -p cordis-rs --example plugin_author --features timer,environment
cargo run --locked -p cordis-rs --example cordis_tutorial -- all
cargo run --locked -p codeagent-plugin-tool-execution --example codeagent_cordis_tutorial
```

HMR 练习使用通用 Loader 的 `tutorial_host`。真实编译、源码替换和失败回退验证见 [Loader README](../../crates/cordis/cordis-loader/README.md)。
