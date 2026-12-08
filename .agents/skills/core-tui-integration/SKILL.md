---
name: core-tui-integration
description: 在 macOS arm64 上按指定 Core 和外部 CodeAgentTUI 分支构建本地联调包，复验 CLI、SDK、真实终端、权限审批、长任务和会话恢复。适用于重新打包 alpha_261206、更新原目录、排查包与进程视图不一致等任务。
---

# Core 与外部 TUI 打包联调

按用户指定的 Core 工作树、TUI 分支、目标目录和验收场景执行。先确认需要验证的改动在哪个提交或工作树，再编译、组包并从交付目录启动。

## 1. 固定两份源码

- 令 `CORE`、`TUI` 为两个源码根目录的绝对路径。对两仓分别运行 `git status --short --branch` 和 `git rev-parse HEAD`，保留工作区修改或补丁的说明。用户要求“刚修好的 Core”时，构建那份工作树；要求最新分支时先 fetch 对应远端并核对提交。
- 用户指定 `alpha_261206` 时，检查 TUI 的 HEAD 与 `origin/alpha_261206` 的关系。保留已验证的本地修复时，把它与上游的提交差异记入记录。用独立 worktree 检出新版本，避免切换正在联调的工作树。
- Core 通过 `Cargo.lock` 固定 Contracts 和 Cordis。该版 TUI 的根清单通过 path 引用随仓提交的 `tmp/codeagent-sdk`，其中含生成的 DTO 和本地补丁。检查 TUI 清单及该 SDK 的 `LOCAL_PATCHES.md`；修改 Core 中的客户端 SDK 后，核实最终 TUI 编入的那份 SDK 是否包含改动。

## 2. 生成 SDK 并分别构建

以下命令在 macOS Apple Silicon 的 Bash 或 Zsh 中运行。设置好 `CORE`、`TUI`，为两仓选择独立的 Cargo 产物目录。两个仓库都有自己的 Rust 工具链，从各自根目录执行 Cargo。

```sh
CORE_TARGET="$CORE/target"
TUI_TARGET="$TUI/target"
(
  set -e
  cd "$CORE"
  export CARGO_TARGET_DIR="$CORE_TARGET"
  python3 -B scripts/export_openapi.py
  python3 -B scripts/generate_rust_sdk.py --from-source
  cargo check --workspace --all-targets --locked
  cargo build --release --locked -p codeagent-core --bin codeagent
)
```

```sh
(
  set -e
  cd "$TUI"
  export CARGO_TARGET_DIR="$TUI_TARGET"
  cargo build --release --locked -p codeagent-tui --bin codeagent-tui
)
```

首次检出和 OpenAPI 契约变化时重新生成 Core SDK。若全目标检查被历史测试阻断，记录首个失败目标，单独执行发布构建以回答“能否打包”。分别报告两条命令的退出状态。复用现成 TUI 需有对应分支或提交及其二进制哈希。正式 CI 多平台发布另见仓库的 `.ci/release.sh`。

## 3. 组包、核验、发布到指定目录

Wiki 生产包使用 [release.yml](../../../.ci/release.yml)。确认页分别选择 Core 和外部 CodeAgentTUI 的分支或标签，默认均为 `master`。Jenkins 按确认的两份提交运行准备步骤和仓库打包脚本，通过 `RELEASE_ARTIFACTS_DIR` 分配每次构建独享的输出目录，并从同一目录归档。Windows x64、Linux x64、Linux ARM64 三个 ZIP 均包含 `bin/codeagent`、`bin/tui/codeagent-tui` 和 `release.json` 后归档，Windows 可执行文件带 `.exe` 后缀。本节后续的终端联调适用于手工验证。

`codeagent` 提供产品 CLI 入口，CLI 的 TUI 插件按相邻的 `tui/codeagent-tui` 查找外部客户端。默认入口先发现或启动独立常驻 Core，再启动 TUI 并交接共享宿主上下文；TUI 使用可续签 SDK transport，退出不停止宿主。`codeagent --standalone` 保留在当前进程装配私有 Core、随窗口退出的行为。ZIP 中的两个入口均为原生可执行文件。命令中的 `SKILL` 指向本技能目录；若在独立分支维护技能，请使用该分支中的路径。

```sh
SKILL="$CORE/.agents/skills/core-tui-integration"
CANDIDATE=$("$SKILL/scripts/package-macos-arm64.sh" \
  "$CORE_TARGET/release" "$TUI_TARGET/release" "$CORE/tmp/integration-staging")
(cd "$CANDIDATE/macos-arm64" && shasum -a 256 -c ../binaries.sha256)
(cd "$CANDIDATE" && shasum -a 256 -c archive.sha256)
```

脚本检查二进制架构、执行权限、解压后两个普通文件的类型与 SHA-256，每次生成独立候选目录。在候选包设置 `BIN="$CANDIDATE/macos-arm64/bin"`，执行下一节的启动冒烟。用户要求覆盖旧联调包时，确认 `DIST` 为旧 ZIP 的父目录；依次完成发布和指纹复核，再用该目录做正式联调。

```sh
# DIST 例如 "$CORE/tmp/dist"，也可为用户指定的绝对路径。
(
  set -eu
  : "${DIST:?先设置联调包的目标目录}"
  mkdir -p "$DIST/macos-arm64"
  # 用已验证的完整目录替换旧布局，先保留可回退的旧目录。
  saved=$(mktemp -d "$DIST/previous.XXXXXXXX")
  mv "$DIST/macos-arm64" "$saved/macos-arm64"
  if ! mv "$CANDIDATE/macos-arm64" "$DIST/macos-arm64"; then
    mv "$saved/macos-arm64" "$DIST/macos-arm64"; exit 1
  fi
  rsync -a --checksum "$CANDIDATE/codeagent-v2-tui-macos-arm64.zip" "$DIST/"
  (cd "$DIST/macos-arm64" && shasum -a 256 -c "$CANDIDATE/binaries.sha256")
  (cd "$DIST" && shasum -a 256 -c "$CANDIDATE/archive.sha256")
)
```

## 4. 从包内入口联调并交付

将 `TEST_WORKSPACE` 设为专用测试工作区的绝对路径，`CODEAGENT3_CONFIG_DIR` 指向独立的绝对测试数据目录，并仅复制本轮需要的模型配置。先用 Core 的 `-p` 走一次真实模型请求，再在真实 PTY 中从产品 CLI 连发两轮。清除现有服务、私有 Core 与 TUI 路径的覆盖，以验证解压包自己启动本地服务。默认窗口退出后显式执行 `codeagent resident-stop --data-dir <本轮测试目录>`；不停止用户原有宿主。用户要求的专项按[联调验收方法](references/acceptance.md)执行。

```sh
BIN="$DIST/macos-arm64/bin"
(cd "$TEST_WORKSPACE" && "$BIN/codeagent" -p '只回复 1+1 的结果')
(cd "$TEST_WORKSPACE" && env -u CODEAGENT_TUI_EXECUTABLE -u CODEAGENT_SERVER_URL -u CODEAGENT_BINARY_PATH \
  PATH="$BIN:$PATH" codeagent)
```

交付时给出 ZIP、解压目录和实际运行入口的绝对路径，两仓提交、二进制与 ZIP 的 SHA-256、模型名、会话 ID、各用例预期与实测、仍存在的阻断。把脱敏证据放在忽略的 `tmp/`。保留复验所需的终端片段、状态和哈希，清理本轮临时配置、进程及重复产物。
