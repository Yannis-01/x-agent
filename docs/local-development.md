# Windows 本地开发与调试

## 产品命令行

```powershell
cargo dev --version
cargo dev --help
cargo dev --output-format json --version
```

`dev` 选择PowerShell 开发脚本。脚本告诉启动器本次构建的 `codeagent` 路径，启动器用原始参数运行程序。版本和帮助由配置加载的 CLI 插件处理，无需服务器令牌或数据目录。脚本默认使用 `target/product-cli` 构建同一个 Core 目标，避开 Windows 上可能被编辑器占用的 `target/debug`。设置 `CARGO_TARGET_DIR` 可以指定构建目录。

在仓库根目录，`cargo dev` 选择开发启动器。未指定包的 `cargo build` 默认只构建产品入口，产物为 `target/debug/codeagent.exe`；`cargo check` 和 `cargo test` 同样只覆盖该入口，需要全工作区时加 `--workspace`。用 `cargo run -p codeagent-core --bin codeagent -- --version` 可直接运行命令。

## 终端界面

先在 `CodeAgentTUI` 仓库根目录运行 `cargo build --locked -p codeagent-tui`。两个仓库放在同一父目录时，在 Core 仓库根目录执行以下命令。

```powershell
cargo build --locked -p codeagent-core --bin codeagent
$env:CODEAGENT_TUI_EXECUTABLE = (Resolve-Path ..\CodeAgentTUI\target\debug\codeagent-tui.exe).Path
$env:Path = "$(Resolve-Path .\target\debug);$env:Path"
codeagent
```

桌面包只包含两个原生程序 `bin/codeagent` 和 `bin/tui/codeagent-tui`，Windows 文件名带 `.exe`。解压后可直接从 `bin` 调用 `codeagent`。`codeagent "hello"` 预填提示词，`codeagent -c` 恢复当前项目最近的会话，`codeagent -s <name-or-id>` 精确恢复会话，`codeagent --session-id <uuid>` 创建指定 ID 的会话。 [TUI 包的构建与校验](operations-and-delivery.md#独立-tui-安装包)

### 共享宿主与 standalone

默认 `codeagent` 先确保常驻宿主就绪，再启动 TUI。后续窗口复用同一宿主；TUI 正常退出、异常退出或关闭最后一个窗口都不停止 Core。`codeagent resident-stop` 显式停止默认宿主；已注册的系统服务使用 `service-stop --data-dir <目录>`。管理操作与普通客户端连接分开。

默认交互入口、resident 管理命令和 Rust SDK 使用同一数据目录规则：显式 SDK `ResidentOptions.data_dir` 优先，其次是绝对路径 `CODEAGENT3_CONFIG_DIR`，未配置时 Windows 使用 `%LOCALAPPDATA%/codeagent/resident`，macOS 使用 `~/Library/Application Support/codeagent/resident`，Linux 使用 `$XDG_DATA_HOME/codeagent/resident` 或 `~/.local/share/codeagent/resident`。当前项目目录随客户端请求传递，不作为宿主身份。

原交互入口的 `~/.cac` 数据不自动迁移或删除。要继续使用该目录，可将 `CODEAGENT3_CONFIG_DIR` 设为其绝对路径；CLI 与 SDK 须选择同一个目录。

只想更换用户 `settings.json` 的位置时，在启动 Core 前将 `CODEAGENT3_SETTINGS_DIR` 设为绝对目录。例如 `$env:CODEAGENT3_SETTINGS_DIR = 'D:\profiles\work'` 会让 Core 读写并监听 `D:\profiles\work\settings.json`。变量未设置或为空时沿用 `CODEAGENT3_CONFIG_DIR` 或默认的 `~/.cac`。这一覆盖不移动 `settings.local.json`、Schema 和运行数据。已有常驻 Core 继续使用启动时的目录，切换目录需要重启对应宿主。启动隔离测试前请清除继承的 `CODEAGENT3_SETTINGS_DIR` 或将其指向测试目录。

`codeagent --standalone [TUI 参数]` 保留私有 Core，模式选项必须放在 TUI 参数之前，入口会消费该选项。私有 Core 随 TUI 退出。相同数据目录不能同时由共享和私有 Core 写入；并行运行时为 standalone 配置独立目录。显式 `--server-url`、`CODEAGENT_SERVER_URL` 和 TUI 的 `--binary` 继续走对应接入，不与 `--standalone` 混用。SDK 的 `CODEAGENT_BINARY_PATH` 不会让产品默认入口退回私有模式；产品入口使用正在执行的 Core 程序发现或启动宿主。

无头 `-p` 和离线认证 CLI 独立装配 Core，需要独占数据目录。已有共享宿主时，无头命令使用独立目录，认证通过 TUI/SDK 操作，或先停止宿主再执行离线命令。

传入 `--settings` 或 `--setting-sources` 时，本地交互与无头命令自动使用独立的私有 Core 和会话目录，不占用常驻服务的实例锁。详见[本次启动的设置](cli-framework.md#本次启动的设置)。

### 客户端边界与责任

| 范围 | 责任 |
|---|---|
| Core bootstrap / CLI | 共享宿主启动、实例互斥、standalone、独立停机；前台入口只管理自己启动的 TUI |
| Core 客户端 SDK | 本机发现、认证、凭据续签、通用 HTTP 客户端配置；不拥有共享 Core 的退出权 |
| 外部 TUI | 使用共享 SDK transport；关闭界面只取消自己的订阅，不调用共享宿主的 close/restart |
| ACP / Desktop / Web | 沿用公开操作、会话与事件契约；各自负责 UI、协议适配、重连和订阅游标 |
| Mobile / 远程接入 | 经网关或已认证的远程端点访问同一 Core；本机发现协议只接受回环地址 |
| Cordis 框架 | 进程内插件、服务、事件和受管资源生命周期；本次不改变框架接口 |

`resident_client_options` 返回带自动续签 transport 的通用 SDK 配置，可选择 Fields、Data 或 Fetch 客户端，并添加响应转换与拦截器。不同客户端打开相同 Session 才表示继续同一会话；客户端各自保存界面状态与消费游标，执行事实由 Core 持有。

共享模式下，TUI 的 `/web` 应打开当前 Core 的 Web 入口，浏览器关闭或 TUI 退出都不停止宿主；standalone 的 Web 连接随私有 Core 结束。浏览器使用现有一次性连接码和浏览器凭据流程，不把设备令牌放入 URL。ACP 适配进程由 IDE 管理，退出只断开连接。新增客户端不需要改变 Cordis 或再创建一套 Agent Runtime。本轮验证共享生命周期和 SDK 接入，未交付新的 ACP、Desktop、Web 或 Mobile 界面。

客户端位于禁止 breakaway 的 Windows Job 时，可以连接已有宿主；首次启动须通过已注册的用户服务，或由允许独立进程的入口先启动宿主。SDK 不会降级为随客户端退出的私有 Core。

Core 向本机 TUI 子进程交接 `CODEAGENT_RESIDENT_BINARY_PATH` 和 `CODEAGENT_RESIDENT_DATA_DIR`，供 SDK 刷新设备凭据；地址和启动令牌仍经子进程环境传递。普通设备令牌没有共享宿主停机权限。外部 TUI 必须使用配套续签适配版本；单次凭据快照不能用于长期连接。

### Windows 共享宿主测试

Windows resident 进程不继承调用方句柄，避免保留发现管道而阻塞调用方读取 EOF。宿主仍要求脱离调用方 Job；禁止 breakaway 的环境会拒绝启动。

Cargo 的测试 Job 可能限制 breakaway。先编译，再从允许独立子进程的终端直接执行测试程序。在 Core 仓库根目录运行：

```powershell
$artifacts = cargo test --locked --no-run --message-format=json -p codeagent-core `
  --test integration |
  ForEach-Object { $_ | ConvertFrom-Json }
if ($LASTEXITCODE -ne 0) { throw 'Test build failed' }
$tests = $artifacts | Where-Object {
  $_.reason -eq 'compiler-artifact' -and $_.profile.test -and
  $_.executable -and $_.target.kind -contains 'test'
}
$testDirectory = Join-Path (Get-Location) ('tmp/resident-native-' + [guid]::NewGuid())
New-Item -ItemType Directory $testDirectory | Out-Null
Push-Location $testDirectory
try {
  foreach ($test in $tests) {
    & $test.executable --test-threads=1 product_cli:: shared_core_cli:: resident_sdk::
    if ($LASTEXITCODE -ne 0) { throw 'Native resident test failed' }
  }
} finally { Pop-Location }
```

测试数据由各用例隔离并停止宿主；本轮日志留在新建的 `tmp/resident-native-*` 目录，验收后仅清理本轮目录。不要通过去掉 breakaway 标记让测试宿主跟随 Cargo 退出。

## 本机服务器

Git Bash 终端使用 `./dev`，PowerShell 终端使用 `./dev.cmd`。

```bash
./dev          # 离线增量构建，然后启动本机服务
./dev token    # 显示客户端使用的访问令牌
./dev build    # 只构建，不启动
./dev online   # 允许联网补齐依赖并启动
```

`./dev` 和 `cargo dev` 都使用仓库 [`.cargo/config.toml`](../.cargo/config.toml) 中的阿里云镜像。首次切换镜像或更换 `CARGO_HOME` 后，在同一开发终端运行 `cargo fetch --locked` 补齐缓存，即可继续使用 `./dev` 和 `./dev build` 离线构建。

服务在终端前台运行，按 Ctrl+C 停止。更改 Rust 源码后，停止服务，再执行 `./dev`；不会自动热更新。
没有修改时复用构建结果，已有依赖从 Cargo 缓存读取。保留 `target/`，不要为了普通重启执行 `cargo clean`。

### 构建缓存上限

Cargo 没有内置的缓存上限。本仓用 `scripts/trim-cargo-cache.ps1` 分别限制两处缓存，超限时先删最久未用的条目：

| 位置 | 默认上限 | 裁剪内容 |
| --- | --- | --- |
| 编译产物（`CARGO_TARGET_DIR`，未设置时为 `target/`） | 20 GB | `incremental/`、`build/`、`deps/` 中可重建的单元产物，`.fingerprint/` 最后 |
| `CARGO_HOME`（默认 `%USERPROFILE%\.cargo`） | 6 GB | `registry/cache`、`registry/src`、`git/checkouts`、`git/db` 中最早使用的 crate |

两处上限互不影响，传 `0` 关闭对应上限；`-Scope target` 或 `-Scope registry` 只处理一处：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/trim-cargo-cache.ps1 -DryRun
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/trim-cargo-cache.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/trim-cargo-cache.ps1 -MaxTargetGB 8 -MaxRegistryGB 4
```

脚本默认只按大小裁剪（超限才删），删掉的产物会在下一次构建时重新编译；`-TargetMaxAgeDays`、`-RegistryMaxAgeDays` 可额外按天数清理。检测到 Cargo 正在写同一目录（锁文件被占用）时脚本拒绝执行，等构建结束，或用 `-DryRun` 先看计划、用 `-Force` 强制裁剪。裁剪不会删除 `registry/index` 和目标目录顶层的可执行文件；注册表被裁剪后，下次离线构建前先执行 `./dev online`。

首次执行会自动生成 `.vscode/.local/server.env`，以后重复使用同一个令牌。该目录已被 Git 忽略。
在另一终端执行 `./dev token`，用输出的令牌连接本机 API。脚本使用 `%LOCALAPPDATA%/CodeAgentCore` 中原有的数据。
运行调试实例前，先停止占用 8765 端口或同一数据目录的其他实例。

## 原启动参数的含义

| 参数 | 含义 |
| --- | --- |
| `CODEAGENT_BEARER_TOKEN` | 服务和客户端使用的访问令牌，启动脚本自动生成并保存 |
| `cargo run` | 构建程序后运行 |
| `--locked` | 按 `Cargo.lock` 构建，拒绝自动改写依赖锁定结果 |
| `--offline` | 禁止联网，使用已有索引和依赖缓存 |
| `-p codeagent-core` | 选择工作区中的服务端包 |
| `--bin codeagent` | 选择包内的主程序 |
| `--` | 在 `cargo run` 中分隔 Cargo 参数与程序参数 |
| `--data-dir` | SQLite、会话和运行状态等数据的保存目录 |
| `--bind 127.0.0.1:8765` | 只在本机的 8765 端口接收连接 |

默认启动命令只启服务，模型问答需要另行配置本机模型。
