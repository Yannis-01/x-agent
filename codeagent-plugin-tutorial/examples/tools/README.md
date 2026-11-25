# 工具模块

两个示例都演示如何把输入转换成文本结果，但接入方式不同。对照学习时，先看各自的输入契约、注册或装载入口，以及如何验证。

| 示例 | 接入方式 | 适合学习 |
| --- | --- | --- |
| [`greet-tool`](greet-tool/README.md) | **进程内**：Rust 插件向本地 Cordis Runtime 发布 `ToolCatalog`；不需要独立制品、签名或安装。 | 工具 Schema、插件配置、参数校验和目录撤回。直接调用目录不会把工具暴露给模型。 |
| [`uppercase-wasi`](uppercase-wasi/README.md) | **第三方**：独立构建 `guest/`，封装 Wasm 组件，由真实宿主验签、匹配能力并调用。 | WIT、版本化请求与回执、Manifest、签名及宿主验证。示例未安装到生产服务端。 |

### 先运行进程内工具

在仓库根目录运行：

```sh
cargo run --locked -p codeagent-tutorial-greet-tool --example run -- Ada Welcome --uppercase
```

预期输出 `WELCOME, ADA!`。`greet-tool/` 自带 `Cargo.toml`、插件源码、运行入口和测试。

### 运行签名 WASI 工具

```sh
rustup target add wasm32-unknown-unknown
cargo build --locked --manifest-path codeagent-plugin-tutorial/examples/tools/uppercase-wasi/guest/Cargo.toml --target wasm32-unknown-unknown --release --target-dir target/tutorial-wasi
cargo run --locked -p codeagent-plugin-tutorial --features wasi-example --example uppercase-wasi -- target/tutorial-wasi/wasm32-unknown-unknown/release/tutorial_uppercase_wasi.wasm
```

预期输出 `HELLO, 世界! STRASSE`。`uppercase-wasi/main.rs` 是宿主验证驱动，不随插件分发；独立制品来自 `guest/`。
