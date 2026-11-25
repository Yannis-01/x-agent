# 01 · 环境搭建

准备 Git 和支持 Rust 2024 Edition 的 Rust/Cargo 工具链。测试布局检查另需 Python 3.11+。在 CodeAgentCore 根目录执行：

```sh
cargo --version
cargo run --locked -p codeagent-plugin-tutorial --example hello
cargo test --locked -p codeagent-plugin-tutorial -p codeagent-tutorial-greet-tool
python -B scripts/check_test_layout.py
```

预期输出 `Hello, CodeAgent!`。首次构建需要可访问依赖源或具有足够的 Cargo 缓存。即使只选教程包，Cargo 也可能检查 workspace 中其他成员的依赖。如果离线报某个依赖缺失，先检查缓存和 Cargo 的 `net.offline` 配置，不要为此修改项目锁文件。

## 同时确认工具示例可用

```sh
cargo run --locked -p codeagent-tutorial-greet-tool --example run -- Ada Welcome
```

看到 `Welcome, Ada!` 后，说明 Cargo 已构建本地工具目录示例。如果提示找不到包，确认终端当前目录包含根 `Cargo.toml`，而不是只打开了示例文件夹。若缺少依赖，等 Cargo 下载完成后再复跑；此步骤不需要模型密钥。
