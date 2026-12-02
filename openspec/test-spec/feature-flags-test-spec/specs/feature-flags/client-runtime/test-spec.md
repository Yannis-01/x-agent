# 测试规格 · 客户端运行时

来源为 `feature-flags-p1/specs/feature-flags/client-runtime/spec.md`。

## 被测单元清单

- 发行版本属性（多条件规则）覆盖注入版本与包版本回退。
- 客户端运行时（状态机）覆盖非阻塞初始化、同进程复用、会话属性和跨进程缓存。

## 测试因子表

| 被测单元 | 因子 | 取值 | 方法论 |
| --- | --- | --- | --- |
| 发行版本属性 | 版本来源 | 注入发布版本、缺省包版本 | 等价类 |
| 客户端运行时 | 生命周期与进程 | 首启、重复启动、第一句柄退出、最后退出、Core 与 TUI 并行 | 状态迁移 |

## 测试场景

### Test Scenario: S-product_version-1

- **Given** 定向规则仅匹配当前构建的产品版本，注入版本不同于默认包版本
- **When** 运行真实宿主入口并求值
- **Then** SHALL 命中发行版本定向规则，未注入版本的构建以包版本定向

### Test Scenario: S-launcher_type-1

- **Given** 启动器设置别名、显式类型、凭据存在标记或 CI 标记
- **When** 构造进程属性
- **Then** SHALL 按入口别名和显式类型规范化，CI 标记优先；缺省使用宿主类型

### Test Scenario: S-process_reuse-1

- **Given** 同一进程初始化两个句柄，第一句柄设置会话属性
- **When** 第一和最后一个句柄依次释放
- **Then** SHALL 在第一句柄退出后保留共享状态，最后退出后关闭订阅

### Test Scenario: S-shared_cache-1

- **Given** Core 已加载一版配置且终端启动进入会话
- **When** TUI 成功刷新共享磁盘，随后再开启新实例
- **Then** SHALL 仅新实例预热新配置，运行中的 Core 继续评估它原来的内存快照

## 负空间场景

### Test Scenario: S-startup-neg-1

- **Given** 无界面客户端的 FlagHub 版本请求在整个命令期间未响应
- **When** 启动并完成该命令
- **Then** SHALL 正常结束且不写入未成功刷新的快照

## 属性不变式

- 同一个进程的活动句柄共享会话值。进程间只使用落盘快照衔接，活动内存状态各自维护。
