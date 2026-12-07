# CodeAgent 插件开发教程

主示例是实现服务端真实 `uppercase` 能力的签名 WASI 插件；Cordis Service、工具目录和事件是帮助理解宿主的基础练习。教程采用 [`dsh-plugin-tutorial`](https://github.com/DumplingHuman/dsh-plugin-tutorial/tree/8e85a2803a2bee15854f694f4147d016bcb3a850) 的「导览 → 编号章节 → 可运行示例」形式；代码使用本仓库的 Rust API，不使用 DSH 的 TypeScript、`defineTool` 或 `cordis.yml`。

## 主示例：签名 WASI 文本工具

[`uppercase-wasi`](../../examples/plugins/tools/uppercase-wasi/README.md) 展示独立 Rust 来宾、WIT、版本化请求／响应、Manifest、签名校验与真实宿主调用。它比本地 `greet-tool` 更适合用作第三方插件模板。

## 基础练习：快速开始

在 CodeAgentCore 根目录运行，不需要模型凭据，也不需要启动服务端：

```sh
cargo run --locked -p codeagent-plugin-tutorial --example hello -- Ada
cargo run --locked -p codeagent-tutorial-greet-tool --example run -- Ada Welcome
cargo test --locked -p codeagent-plugin-tutorial -p codeagent-tutorial-greet-tool
```

前两条分别输出 `Hello, Ada!` 和 `Welcome, Ada!`。第二个示例使用真实的 `ToolCatalog`，但只在本地 Runtime 中运行，不向模型暴露工具。

## 学习目录

| 章节 | 读完能做什么 |
| --- | --- |
| [00 · 术语和选型](00-glossary.md) | 判断应写进程内插件、Worker 还是 Wasm 模块 |
| [01 · 环境搭建](01-setup.md) | 从仓库根目录运行示例和检查 |
| [02 · Cordis 基础](02-cordis-basics.md) | 实现插件、声明依赖、发布与撤回类型化服务 |
| [03 · 第一个工具](03-first-tool.md) | 注册 `greet`、校验输入、调用与测试 |
| [04 · 插件配置](04-plugin-config.md) | 分离本地配置、发布清单和凭据 |
| [05 · 事件与资源](05-events.md) | 将监听器和后台任务绑定到代次 |
| [06 · 模型适配器](06-llm-adapter.md) | 找到模型契约、适配层和测试入口 |
| [07 · 会话与持久化](07-session.md) | 区分会话作用域、插件代次和重启恢复 |
| [08 · 后台任务与子代理边界](08-jobs-subagent.md) | 管理代次内任务并识别宿主调度边界 |
| [09 · 打包与发布](09-publish.md) | 生成待签数据、校验签名包并离线安装 |
| [10 · 参考与排查](10-reference.md) | 按问题定位源码和测试 |
| [附录 · Cordis 教程第七章：接入工具目录](cordis-tutorial-tools.md) | 把 Cordis 的服务调用方式接到本仓的 `ToolCatalog`，并验证卸载 |
| [附录 · Core 原生插件装配](native-loader.md) | 理解内置插件的 Loader 管理、可信 DLL 入口与更新边界 |
| [附录 · 第三方 Worker／Wasm](external-plugins.md) | 从外部运行时的宿主契约开始开发 |

## 示例模块

- [生命周期](../../examples/plugins/lifecycle/README.md)：`hello` 演示 Service 的发布与撤回，`events` 演示监听器随插件代次撤回。
- [工具开发](../../examples/plugins/tools/README.md)：对照进程内的 `greet-tool` 和独立构建、由宿主验签调用的 `uppercase-wasi`。

[示例目录](../../examples/plugins/README.md)展示模块结构，[示例速查](examples.md)集中列出命令和预期输出。这些例子不改变生产服务端配置。
