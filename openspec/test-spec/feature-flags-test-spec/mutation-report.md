# SDK 接口变异复验

工具为 cargo-mutants 27.1.0。范围为 SDK 的 HTTP 状态处理、保存组判定、发布路径和批量属性更新的选定变异。功能回归另外覆盖显式超时与 Core 账号观察者。

| 轮次 | SDK 提交 | 检出 | 漏检 | 无法编译 | 可运行变异得分 |
|---|---|---:|---:|---:|---:|
| 1 | `c8d1ff7` | 15 | 1 | 1 | 93.75% |
| 2 | `eaa46c4`，复跑唯一漏检项 | 1 | 0 | 0 | 100% |

两轮生产代码相同。补测后，原选定集合累计检出 16/16 个可运行变异。第一轮无法编译的变异试图为 `reqwest::Response` 构造 `Default::default()`。

## 首轮漏检

`RefreshDriver::fetch_and_publish` 的 `feature_count > 0` 被改为 `>= 0`。磁盘已有版本 2 但特性表为空时，变异误将该版本用于版本比较，并返回 `Unchanged`。补充 `empty_cached_snapshot_still_fetches_the_same_version`，要求实际获取快照并返回 `Updated`。第二轮的失败断言为 `Unchanged` 与 `Updated` 不相等。

上述结果覆盖 SDK 选定变异集合。Core 使用规格回归和覆盖率检查。
