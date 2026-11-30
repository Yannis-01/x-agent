# Rust Cordis 在线换版示例

这个示例在同一个 HTTP 服务进程里切换插件。它使用真实的 `cordis-rs` 插件和 ServiceSlot，并在旧调用结束前保留旧服务。

```powershell
. ./scripts/enter-dev-env.ps1
cargo run --locked -p cordis-hotplug -- 18888
```

打开 `http://127.0.0.1:18888`，按以下步骤操作：

1. 启用 v1，输入一段文字，开始一个 5 秒的慢调用。
2. 在它完成前切到 v2，再发起一个短调用。
3. 旧调用仍由 v1 完成，返回大写文字；新调用由 v2 完成，返回反转的文字。页面上的进程编号不变。
4. 尝试失败升级，确认当前版本仍然可用。
5. 禁用插件，确认新调用被拒绝；已经开始的调用完成后，资源数量降为零。

这里的资源数量是示例登记并清理的插件资源计数，不是整个进程的内存大小或操作系统句柄总数。

这些步骤对应的自动检查：

```powershell
cargo test --locked -p cordis-hotplug
cargo test --locked -p cordis-rs --all-features --test hot_swap --test graceful_retirement
```

也可以用真实 Chrome 自动点击页面。先构建示例，再指定本机 Chrome 和示例程序的实际位置：

```powershell
$env:CARGO_TARGET_DIR = Join-Path (Get-Location) '.tools/core-review-target'
cargo build --locked -p cordis-hotplug
$env:CODEAGENT_TEST_CHROME = 'C:/Program Files/Google/Chrome/Application/chrome.exe'
$env:CORDIS_HOTPLUG_BINARY = Join-Path $env:CARGO_TARGET_DIR 'debug/cordis-hotplug.exe'
node --test examples/plugins/cordis-hotplug/tests/browser.test.mjs
```

检查使用单独的服务进程和浏览器配置，完成后关闭。没有指定这两个环境变量时，测试会跳过，不能据此说浏览器检查通过。Windows 工作区文件的权限标签可能与普通宿主不同；本轮在正常宿主中运行，测试复制程序后会核对 SHA-256。

浏览器用例检查旧 v1 调用和新 v2 调用同时存在、失败升级保留 v2、停用后拒绝新调用，以及已有调用完成后资源归零。页面操作通过真实鼠标点击进入 HTTP 接口。运行后生成[浏览器记录](../../../output/cordis-hotplug/hotplug-browser-evidence.json)、[切换时的页面](../../../output/cordis-hotplug/during-cutover.png)和[停用后的页面](../../../output/cordis-hotplug/after-disable.png)。这些是忽略目录中的本地或 CI 验收产物，不随 MR 提交。应用中的 Worker/WASI 插件管理使用另一条测试链。

示例只监听本机地址，版本实现已经编入宿主。它展示已知 Rust 实现的在线切换；签名 Worker/WASI 包的安装、启用和换版由应用层处理，新 ID 的首次在线绑定仍未完成。完整范围见[设计和用法](../../../docs/cordis-native-contract.md)及[实际测试结果](../../../docs/cordis-audit/validation.md)。
