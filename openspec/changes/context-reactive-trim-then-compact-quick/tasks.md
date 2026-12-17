# 超限恢复：先裁剪再压缩，压缩是必要步骤

## 1. compact-reactive

- [x] 1.1 `footprint.rs`：`current_round` 取代按最后一条用户消息定位。
- [x] 1.2 `state.rs`：失败序列内记录超限次数，去掉压缩停滞标记。
- [x] 1.3 `trim.rs`：把最后一轮以前的工具结果换成占位文本，不落盘。
- [x] 1.4 `reactive.rs`：分段恢复（裁剪 → 压缩，最多 3 次）与整会话压缩兜底；流程日志。
- [x] 1.5 `context_persist::recovery`：随落盘裁剪一起删除。

## 3. 验证

- [x] 3.1 单元测试与集成测试；rustfmt、crate 级 cargo clippy、rustdoc、测试布局检查。
