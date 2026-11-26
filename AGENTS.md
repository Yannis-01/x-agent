# CodeAgent 代码规则

## Cordis 插件模块

- 插件设计先从业务目标、应有行为、状态与资源所有权推导职责和生命周期，再映射当前 rust-cordis 接口；不要直接用现有接口或示例限定插件设计。设计与接口存在差距时，先做[问题归因](docs/developer-guide.md#12-区分插件问题与框架问题)。
- rust-cordis 接口缺失、实现缺陷或只能绕行的问题，记录到 [followup 台账](docs/cordis-followups.md)，明确插件和框架负责人并反馈。先用有边界且可验证的 workaround 推进开发；框架更新后由插件负责人完成替换和临时方案清理，在最终提交状态下重跑原复现及受影响回归，以通过结果关闭跟进项。
- `plugins/` 下的 Rust crate 统一使用 `src/plugin.rs` 作为 Cordis 适配入口。生命周期实现、类型化 Service 发布及代次控制集中在 `plugin` 模块，较大的适配按职责拆入 `src/plugin/`。
- 工具、模型和存储等业务实现保留各自的职责模块。插件入口通过 crate 根重新导出公共类型。验证插件生命周期的主集成套件使用 `tests/plugin.rs`。

## Rust 测试

- 测试用例和测试辅助文件统一放在各 crate 与 `src/` 同级的 `tests/`。`src/` 禁止放置 `tests.rs`、`tests/` 子目录、独立测试辅助文件及内联测试用例。
- 单元测试放在 `tests/unit/`，按源模块的相对路径组织。需要访问私有接口时，在所属源模块用 `#[cfg(test)]` 和 `#[path = "..."]` 声明入口。必须与生产类型定义同址的测试钩子也使用 `#[cfg(test)]`。
- 集成测试通过公开接口验证，入口位于 `tests/<snake_case>.rs`。共享辅助模块和夹具分别放在 `tests/support/`、`tests/fixtures/`。
- 使用 `python -B scripts/check_test_layout.py` 检查文件布局。详细约定见[工程质量设计](docs/engineering-quality.md#测试文件组织)。
