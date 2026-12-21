# CodeAgent Windows Installer (`AgentInstaller`)

基于 **NSIS (极简自解压引导) + Tauri v2 (WebView2 界面) + Rust 安装内核 + 双层插件扩展机制** 实现的离线可定制安装器。

## 架构分层

| 层级 | 目录 | 职责 |
|---|---|---|
| **NSIS 极简引导层** | `nsis/installer.nsi` | 对引导主程序做 LZMA 压缩自解压（已压缩 payload 归档免二次压缩）、WebView2 注册表预检、透传 `/S`、`/D=`、`--upgrade` 等参数给 Rust 可执行文件并传递退出码，不包含任何旧式 NSIS 页面或业务脚本 |
| **Tauri v2 宿主层** | `crates/installer-app` | 920×600 无边框 WebView2 桌面 UI + `--silent` / `--uninstall` 无头命令行双模式入口 |
| **离线前端层** | `ui/` | 1:1 复刻 `codeagent_b.html` 方案 B 视觉与 7 步流程；Tailwind CSS 编译为本地静态 CSS，零外部 CDN 依赖 |
| **Rust 核心引擎** | `crates/installer-core` | 真实系统环境检测、路径/磁盘校验、SHA-256 校验与安全解压、事务安装与失败回滚、PATH / 快捷方式 / 开机自启 / 控制面板卸载注册、自删除卸载器 |
| **插件契约层** | `crates/installer-plugin-api` | 定义 `InstallerPlugin` 编译期 Trait 与 `ExternalPluginManifest` 运行期 JSON 插件契约 |

## 保留的扩展插件与环境定制能力（适配后续网络隔离环境）

详见完整扩展指南：[docs/EXTENDING.md](docs/EXTENDING.md)。支持三层扩展方式：

1. **环境 Profile（`profiles/<name>/installer-profile.json`）**
   - 内置 `profiles/external/`（外部环境默认）与 `profiles/airgap-template/`（网络隔离环境定制模板）。
   - 免改 Rust 代码即可裁剪或覆盖内置环境检测项（`os`/`webview2`/`disk`/`memory`/`gpu_terminal`/`running_process`），并支持 5 种零代码声明式检查器（`file`、`env_var`、`registry`、`tcp`、`command`）。
   - 构建时通过 `-Profile <name>` 一键切换目标环境。
2. **编译期 Rust Trait 插件（`InstallerPlugin`）**
   - 实现 `installer_plugin_api::InstallerPlugin` 并注册到 `PluginManager`。
   - 可注入自定义组件（`ComponentSpec`）、环境检测项（`EnvCheckItem`，支持按 `key` 替换内置项），以及 `before_install` / `install_component` / `after_install` / `before_uninstall` / `uninstall_component` / `after_uninstall` / `rollback` 全生命周期钩子。
3. **运行期外部声明式插件（`profiles/<name>/plugins/*.plugin.json`）**
   - 无需重编译 Rust：在对应 Profile 的 `plugins/` 目录放入 `*.plugin.json`（及可选组件 ZIP、环境检测或钩子可执行文件）即可自动发现加载并纳入 SHA-256 清单校验。

## 构建安装包

### 1. 使用默认占位可执行文件（直接可运行验证）
```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1
```
产物输出在 `dist\CodeAgent-Setup-2.4.0-x64.exe` 及 `.sha256`。

### 2. 打包真实 `AgentCore` + `AgentTUI` 产物（Windows 本地）
先在 `AgentCore` 与 `AgentTUI` 编译 Release 产物（脚本会自动探测仓库根目录下的 `target\release\codeagent.exe` 与同级 `AgentTUI\target\release\codeagent-tui.exe`），或显式指定路径：
```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1 `
  -CoreBin ..\..\target\release\codeagent.exe `
  -TuiBin ..\..\..\AgentTUI\target\release\codeagent-tui.exe
```

### 3. Linux CI 交叉编译打包（`cargo xwin` + `llvm-rc` + `makensis`）
直接消费 `.ci/package_desktop.py` 或 `.ci/wiki_desktop.py` 产出的 `codeagent-<version>-windows-x64.zip`（避免重复编译 Core 与 TUI）：
```bash
python3 -B packaging/windows-installer/scripts/build_installer.py \
  --desktop-zip tmp/ci/packages/codeagent-2.4.0-windows-x64.zip \
  --output-dir tmp/ci/packages
```
> Linux 构建机依赖：`cargo-xwin`、`llvm-rc`（随 LLVM 安装）、`nsis`（`apt-get install -y nsis`）。离线构建环境无 `node_modules` 时，脚本会自动回退使用已入库的 `ui/src/styles/app.css`。

### 4. 打包 WinRestrictedSandbox

安装器的“隔离执行”组件是 WinRestrictedSandbox 的 `wrsb.exe`。
传入它的路径，脚本会校验同目录的 `SHA256SUMS`，再把它、`LICENSE` 和 `NOTICE` 打进
`components/sandbox.zip`：

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1 `
  -CoreBin ..\AgentCore\target\release\codeagent.exe `
  -TuiBin ..\AgentTUI\target\release\codeagent-tui.exe `
  -WrsbBin D:\sandbox\WinRestrictedSandbox\release\wrsb.exe
```

不传 `-WrsbBin` 时，脚本依次查找环境变量 `WRSB_BIN` 和同级目录
`..\WinRestrictedSandbox\release\wrsb.exe`。都没有时，沙箱组件不进安装包，
安装界面也不提供它；`-RequireRealProduct` 构建会直接报错。安装时选中该组件会把 `wrsb.exe` 放到
`<安装目录>\bin\sandbox\`，这是运行时查找它的位置。

“所有用户”安装会以管理员身份登记 WinRestrictedSandbox 服务，之后 Bash 工具的命令
可以使用提权模式。“当前用户”安装无法登记机器级服务，安装日志会给出提示，此时只有
PowerShell 命令能进沙箱。卸载时安装器会先清理沙箱账户并移除服务，再删除程序文件。

## 常用运行参数

- 图形界面安装：直接双击 `CodeAgent-Setup-2.4.0-x64.exe`
- 静默安装到指定目录：`CodeAgent-Setup-2.4.0-x64.exe /S /D=C:\Path\To\CodeAgent`
- 隔离测试静默安装（不改写系统 PATH / 快捷方式 / 卸载注册表）：
  `CodeAgent-Setup-2.4.0-x64.exe /S --no-path --no-shortcut --no-register-uninstaller /D=C:\Temp\CodeAgentTest`
- 卸载：`"<install_dir>\uninstall.exe" --uninstall --silent --install-dir "<install_dir>"`
