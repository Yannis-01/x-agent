# 响应式压缩的裁剪：按预算分段、图片也裁、引用不带预览

## 1. context-persist

- [x] 1.1 `recovery.rs`：`persist_for_recovery(session_id, before, keep_recent, budget_tokens)` 按
  预估 token 预算从旧到新落盘；文本结果与图片块都可裁；单条超预算仍落盘。
- [x] 1.2 `persist.rs`：`build_persisted_reference`、`build_persisted_image_reference`（不带预览）。
- [x] 1.3 `media.rs`：`store_image`；`turn.rs`：落盘（`store_result`）与写回（`write_back`）拆出复用。
- [x] 1.4 单元测试 `tests/unit/codeagent/context_persist/recovery.rs`（11 个）。

## 2. compact-reactive

- [x] 2.1 解析模型时一并读取上下文窗口；`footprint.rs::trim_budget` 计算
  `max(窗口 × 20%, 50_000)`。
- [x] 2.2 两次裁剪（当前轮以前、当前轮里）各自按预算进行。
- [x] 2.3 单元测试（裁剪预算 1 个）与集成测试（按预算分段、图片结果 2 个）。

## 3. 验证

- [x] 3.1 rustfmt、crate 级 cargo clippy 无新增问题；测试布局检查通过。
