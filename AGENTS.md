# CodeAgent 代码规则

## Rust Cordis API 文档

- 公开 API 的统一阅读入口为 `docs/rust-cordis-api/index.html`，由源码 AST、既有逐 API 行为审查和 `scripts/cordis_api_audit/api_reference_content.py` 生成；不要手改 HTML 或另建并行接口清单。
- Rust 接口或行为变化时，按原有审查流程检查实现与回归，更新行为说明和受影响模块导读，然后运行 `python -B scripts/cordis_api_audit/build_api_reference.py` 及 `--check`。新增 API 必须有模块归属；TS 对应项只链接已确认的固定版本接口。
- AST 清单、审计快照、运行证据及性能结果只写入忽略的 `tmp/`、`target/` 或 CI 制品；不作为文档生成的入库输入。教程、生成的 API HTML、人工维护的说明与正常测试夹具保留在仓库。

## Cordis 插件模块

- 业务插件放在 `crates/core/plugins/<业务域>/<L2>/`，业务域使用 `docs/plugin-boundaries.md` 中的八个领域。`package.metadata.codeagent` 声明相同的领域及逻辑职责；每个已交付 L2 唯一一个 crate；L0 公共端口和 Service 契约统一放在 `crates/core/contracts/`，传输 DTO 放在 `crates/core/wire/core-wire/`。
- `crates/core/plugins/` 下的 Rust crate 统一使用 `src/plugin.rs` 作为 Cordis 适配入口。生命周期实现、类型化 Service 发布及代次控制集中在 `plugin` 模块，较大的适配按职责拆入 `src/plugin/`。
- 工具、模型和存储等业务实现保留各自的职责模块。插件入口通过 crate 根重新导出公共类型。验证插件生命周期的主集成套件使用 `tests/plugin.rs`。

## Rust 测试

- 测试用例和测试辅助文件统一放在各 crate 与 `src/` 同级的 `tests/`。`src/` 禁止放置 `tests.rs`、`tests/` 子目录、独立测试辅助文件及内联测试用例。
- 单元测试放在 `tests/unit/`，按源模块的相对路径组织。需要访问私有接口时，在所属源模块用 `#[cfg(test)]` 和 `#[path = "..."]` 声明入口。必须与生产类型定义同址的测试钩子也使用 `#[cfg(test)]`。
- 集成测试通过公开接口验证，入口位于 `tests/<snake_case>.rs`。共享辅助模块和夹具分别放在 `tests/support/`、`tests/fixtures/`。
- 使用 `python -B scripts/check_test_layout.py` 检查文件布局。详细约定见[工程质量设计](docs/engineering-quality.md#测试文件组织)。
