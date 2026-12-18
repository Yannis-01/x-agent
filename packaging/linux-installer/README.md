# CodeAgent Linux Installer (`.run` + `install.sh`)

CodeAgent 的 Linux 安装包与 [packaging/windows-installer](file:///D:/codeagent-rust/AgentCore/packaging/windows-installer) 共用同一套 Rust 安装引擎（`installer-plugin-api`、`installer-core`）及区域 Profile / 扩展插件体系（`packaging/windows-installer/profiles/<profile>/`）。

## 交付产物

1. **单文件自解压安装包**：
   - `CodeAgent-Setup-<version>-linux-x64.run` / `CodeAgent-Setup-<version>-linux-arm64.run`
   - 若指定非 `external` Profile：`CodeAgent-Setup-<version>-<profile>-linux-{x64,arm64}.run`
   - 配套校验文件：`*.run.sha256`
   - 格式为纯 POSIX `#!/bin/sh` 自解压头 + `.tar.gz`，完全兼容 `AgentCore` 自更新契约（`<staged> --upgrade` 与 `CLI_INSTALL_DIR`）。
2. **一键式下载安装与环境变量激活脚本**：
   - `install.sh`（非 `external` Profile 为 `install-<profile>.sh`）

## 用户侧使用方式

### 1. 一键在线下载安装并立即在当前终端激活（无需重开终端）

```bash
# Bash / Zsh：通过 source / . 执行，安装完成后立即生效 codeagent 与 CLI_INSTALL_DIR
source <(curl -fsSL https://your-mirror/releases/v2.4.0/install.sh)
# 或使用环境变量指定镜像源与版本
CODEAGENT_BASE_URL="https://your-mirror/releases/v2.4.0" . <(curl -fsSL https://your-mirror/releases/v2.4.0/install.sh)
```

### 2. 标准单行安装（自动写入 `~/.profile`、`~/.bashrc`、`~/.zshrc` 或 Fish 配置）

```bash
curl -fsSL https://your-mirror/releases/v2.4.0/install.sh | sh
# 安装结束后若需当前终端立即生效：
. "$HOME/.local/share/CodeAgentCLI/env.sh"
```

### 3. 本地离线安装包（交互向导 / 静默 / 升级 / 卸载）

```bash
# 交互式纯文本向导
chmod +x CodeAgent-Setup-2.4.0-linux-x64.run
./CodeAgent-Setup-2.4.0-linux-x64.run

# 静默安装到当前用户目录 (~/.local/share/CodeAgentCLI, 配置目录 ~/.cac)
./CodeAgent-Setup-2.4.0-linux-x64.run --silent

# 系统级安装 (/opt/CodeAgentCLI, /usr/local/bin/codeagent, /etc/profile.d/codeagent.sh)
sudo ./CodeAgent-Setup-2.4.0-linux-x64.run --silent --scope all

# 原位升级与卸载
./CodeAgent-Setup-2.4.0-linux-x64.run --silent --upgrade
~/.local/share/CodeAgentCLI/uninstall --silent
~/.local/share/CodeAgentCLI/uninstall --silent --purge-data
```

## 构建命令

```bash
# 基于桌面 ZIP（推荐，在 CI 或构建机复用已编译的 codeagent / codeagent-tui）
python3 packaging/linux-installer/scripts/build_installer.py \
  --platform linux-x64 \
  --desktop-zip tmp/ci/packages/codeagent-2.4.0-linux-x64.zip \
  --profile external \
  --output-dir packaging/linux-installer/dist

# 同步集成桌面打包脚本
python3 .ci/package_desktop.py --platform linux-x64 --with-linux-installer --output tmp/ci/packages
```
