## Why

CodeAgent 的声明式 Hooks 需要接入实际业务运行时，当前模型、会话和权限契约持续演进。

## What Changes

- 复核并完善工具改写与权限决策的两阶段适配。
- 接入可完整表达声明式行为的原生事件，记录需要业务 crate 补充的能力。

## Capabilities

### New Capabilities
- `hooks-native-compatibility` 通过原生业务契约消费声明式 Hook。

### Modified Capabilities

## Impact

Hooks crate、现有 Bootstrap 集成测试和兼容映射表。
