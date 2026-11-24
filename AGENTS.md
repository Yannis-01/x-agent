# CodeAgent 代码规则

## Rust 测试

- 测试用例和测试辅助文件统一放在各 crate 与 `src/` 同级的 `tests/`。`src/` 禁止放置 `tests.rs`、`tests/` 子目录、独立测试辅助文件及内联测试用例。
- 单元测试放在 `tests/unit/`，按源模块的相对路径组织。需要访问私有接口时，在所属源模块用 `#[cfg(test)]` 和 `#[path = "..."]` 声明入口。必须与生产类型定义同址的测试钩子也使用 `#[cfg(test)]`。
- 集成测试通过公开接口验证，入口位于 `tests/<snake_case>.rs`。共享辅助模块和夹具分别放在 `tests/support/`、`tests/fixtures/`。
- 使用 `python -B scripts/check_test_layout.py` 检查文件布局。详细约定见[工程质量设计](docs/engineering-quality.md#测试文件组织)。
