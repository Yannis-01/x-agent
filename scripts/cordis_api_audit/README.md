# API 文档生成与可重复检查

公开入口为 `docs/rust-cordis-api/index.html`。本目录保留生成器、人工维护的行为规则、模块导读、固定 TS 4.0.5 对照测试，以及可选性能测量程序；不保存审计快照、历史报表或运行证据。

```powershell
. ./scripts/enter-dev-env.ps1
python -B scripts/cordis_api_audit/build_api_reference.py
python -B scripts/cordis_api_audit/build_api_reference.py --check
python -B -m unittest discover -s scripts/tests -p 'test_cordis_*.py'
```

生成器自动调用 Rust AST 提取器并应用 `build_native_review.py` 中的既有逐 API 行为规则。该规则文件保留一个手工源码树审查检查点；实现变化后先检查代码和受影响回归，再更新说明及检查点。没有自动批准变更的命令。

AST 与逐 API JSON 默认临时生成并清理；使用 `--work-dir tmp/cordis-api` 可保留诊断文件。仓库中不需要任何生成清单作为 HTML 的输入。CI 的中间数据使用独立制品保存，不提交到 Git。

固定 TS 对照是可复现的测试源码：

```powershell
npm ci --prefix scripts/cordis_api_audit/oracle --ignore-scripts --no-audit --no-fund
node scripts/cordis_api_audit/oracle/verify.mjs
```

对照程序比较明确列出的场景，任何差异或运行期间源码变化都会返回失败。JSON 写到标准输出；需要保存时重定向到忽略的 `tmp/`，例如 `tmp/cordis-checks/compat-v4.json`。这不代表任意 JS 插件或完整 DSH 业务运行时等价。

正常 Rust 回归、Criterion 和同场景测量程序仍可运行：

```powershell
cargo test --locked -p cordis-rs --all-features
cargo bench --locked -p cordis-rs --bench runtime_paths
python -B scripts/cordis_api_audit/performance_compare.py --help
```

性能程序默认将结果及逐次记录写入忽略的 `tmp/cordis-benchmark/`；不生成仓库内的历史报告。正式测量条件以命令选项和代码检查为准，不能把旧测量当作当前源码的性能结论。
