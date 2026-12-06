# Windows 本地开发与调试

## 产品命令行

```powershell
cargo dev --version
cargo dev --help
cargo dev --output-format json --version
```

`dev` 选择PowerShell 开发脚本。脚本告诉启动器本次构建的 `codeagent-core` 路径，启动器用原始参数运行程序。版本和帮助由配置加载的 CLI 插件处理，无需服务器令牌或数据目录。脚本默认使用 `target/product-cli` 构建同一个 Core 目标，避开 Windows 上可能被编辑器占用的 `target/debug`。设置 `CARGO_TARGET_DIR` 可以指定构建目录。

在仓库根目录，`cargo dev` 选择开发启动器。未指定包的 `cargo build` 默认只构建产品入口，产物为 `target/debug/codeagent-core.exe`；`cargo check` 和 `cargo test` 同样只覆盖该入口，需要全工作区时加 `--workspace`。用 `cargo run -p codeagent-core --bin codeagent-core -- --version` 可直接运行命令。

## 终端界面

先在 `CodeAgentTUI` 仓库根目录运行 `cargo build --locked -p codeagent-tui`。两个仓库放在同一父目录时，在 Core 仓库根目录执行以下命令。

```powershell
cargo build --locked -p codeagent-core --bin codeagent
$env:CODEAGENT_TUI_EXECUTABLE = (Resolve-Path ..\CodeAgentTUI\target\debug\codeagent-tui.exe).Path
$env:Path = "$(Resolve-Path .\target\debug);$env:Path"
codeagent
```

TUI 安装包提供 `bin/codeagent` 和 `bin/tui/codeagent-tui`，Windows 文件名带 `.exe`。解压后可直接从 `bin` 调用 `codeagent`。`codeagent "hello"` 预填提示词，`codeagent -c` 恢复当前项目最近的会话，`codeagent -s <name-or-id>` 精确恢复会话，`codeagent --session-id <uuid>` 创建指定 ID 的会话。 [TUI 包的构建与校验](operations-and-delivery.md#独立-tui-安装包)

## 本机服务器

Git Bash 终端使用 `./dev`，PowerShell 终端使用 `./dev.cmd`。

```bash
./dev          # 离线增量构建，然后启动本机服务
./dev token    # 显示网页和客户端使用的访问令牌
./dev build    # 只构建，不启动
./dev online   # 新增依赖后，允许从 RsProxy 下载并启动
```

服务在终端前台运行，按 Ctrl+C 停止。更改 Rust 源码后，停止服务，再执行 `./dev`；不会自动热更新。
没有修改时复用构建结果，已有依赖从 Cargo 缓存读取。保留 `target/`，不要为了普通重启执行 `cargo clean`。

首次执行会自动生成 `.vscode/.local/server.env`，以后重复使用同一个令牌。该目录已被 Git 忽略。
网页地址为 http://127.0.0.1:8765/ui；在另一终端执行 `./dev token`，将输出填入“本机访问令牌”。
其他客户端也应使用这个令牌。脚本使用 `%LOCALAPPDATA%/CodeAgentCore` 中原有的数据。
运行调试实例前，先停止占用 8765 端口或同一数据目录的其他实例。

## 原启动参数的含义

| 参数 | 含义 |
| --- | --- |
| `CODEAGENT_BEARER_TOKEN` | 服务和客户端使用的访问令牌，启动脚本自动生成并保存 |
| `cargo run` | 构建程序后运行 |
| `--locked` | 按 `Cargo.lock` 构建，拒绝自动改写依赖锁定结果 |
| `--offline` | 禁止联网，使用已有索引和依赖缓存 |
| `-p codeagent-core` | 选择工作区中的服务端包 |
| `--bin codeagent-core` | 选择包内的主程序 |
| `--` | 在 `cargo run` 中分隔 Cargo 参数与程序参数 |
| `--data-dir` | SQLite、会话和运行状态等数据的保存目录 |
| `--bind 127.0.0.1:8765` | 只在本机的 8765 端口接收连接 |

默认启动命令只启服务，模型问答需要另行配置本机模型。
