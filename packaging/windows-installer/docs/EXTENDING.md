# 环境配置与插件扩展指南

`AgentInstaller` 采用 **Profile 驱动 + 双层插件扩展** 架构，使「当前外部环境」与「未来网络隔离（Air-Gap）环境」的差异可以完全通过配置和插件扩展解决，无需修改安装器核心代码。

---

## 一、通过 Profile 快速切换环境

每个环境对应 `profiles/<profile-name>/` 目录，包含：

```text
profiles/<profile-name>/
├── installer-profile.json          # 品牌文案、环境检测策略、插件过滤规则
├── plugins/
│   └── *.plugin.json               # 该环境下提供的扩展组件、额外环境检测和钩子
└── components/                     # （可选）各扩展组件的真实 .zip 压缩包或源目录
```

仓库内置了两套 Profile：
- `profiles/external/`：当前外部环境默认配置。
- `profiles/airgap-template/`：网络隔离环境定制模板，可直接复制修改为 `profiles/airgap-prod/` 等。

打包时通过 `-Profile` 参数切换即可：

```powershell
# 打外部环境安装包（默认）
powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1 -Profile external

# 打网络隔离环境安装包（输出 CodeAgent-Setup-2.4.0-airgap-template-x64.exe）
powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1 -Profile airgap-template
```

---

## 二、扩展环境检测（`env_checks`）

### 1. 裁剪或调整内置检测项

内置检测项的固定 `key` 包括：`os`、`webview2`、`disk`、`memory`、`gpu_terminal`、`running_process`。
在 `installer-profile.json` 中可按需禁用或覆盖阈值：

```json
"env_checks": {
  "disabled_keys": ["gpu_terminal"],
  "overrides": {
    "disk": { "required": true, "min_mb": 2048 },
    "memory": { "required": true, "min_gb": 16 }
  }
}
```

### 2. 零代码声明式自定义检测（`custom_checks`）

支持 5 种内置检测器，无需编写 Rust 代码：

| `kind` | 说明 | 关键字段 |
|---|---|---|
| `file` | 检查本地文件或目录是否存在（支持 `%LOCALAPPDATA%` / `${INSTALL_DIR}` / `${PAYLOAD_DIR}`） | `path`, `must_be_dir` |
| `env_var` | 检查环境变量是否设置及可选期望值 | `name`, `expected` |
| `registry` | 检查 `HKLM` / `HKCU` 注册表项或键值 | `hive`, `subkey`, `value_name`, `expected` |
| `tcp` | 带超时的 TCP 连通性探测（适合内网网关/私有源连通性预检） | `host`, `port`, `timeout_ms` |
| `command` | 调用相对载荷目录的检测脚本/可执行文件，标准输出返回 `ExternalEnvCheckOutput` JSON | `command`, `args` |

### 3. 插件覆盖或注入检测项

无论是 Rust `InstallerPlugin::env_checks(...)` 还是外部 `*.plugin.json` 中的 `env_checks`，如果返回的 `key` 与内置项相同，将**原地替换**该内置项；若是新 `key` 则自动追加显示在步骤 2 列表中。

---

## 三、扩展插件与组件

### 方式 1：运行期声明式插件（推荐，免编译）

在 `profiles/<name>/plugins/*.plugin.json` 中声明 `components`、`env_checks` 和生命周期 `hooks`（`before_install` / `after_install` / `before_uninstall` / `after_uninstall` / `rollback`）：

- 组件的 `payload_zip`（如 `components/corp_ca.zip`）会被 `prepare-payload.ps1` 自动识别、计算 SHA-256 写入 `payload-manifest.json`，并在安装时安全解压到 `<install_dir>/<target_subdir>`。
- 钩子程序通过标准输入接收 JSON 上下文（含 `hook`、`plugin_id`、`data`），支持超时控制与失败触发安装事务回滚。

### 方式 2：编译期 Rust Trait 插件（深度内嵌定制）

当隔离环境需要调用复杂 Windows API、加密验签或内嵌业务逻辑时，实现 `installer_plugin_api::InstallerPlugin` 并通过 `PluginManager::register(...)` 挂载即可。
