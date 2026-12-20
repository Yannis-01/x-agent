# ripgrep

本目录存放随 CodeAgent 发布的 ripgrep 可执行文件。Glob 和 Grep 工具通过子进程
调用其中的 `rg`，不使用用户机器上安装的版本。升级时替换全部平台的可执行文件，
并同步更新本文件的校验值。

## 版本与来源

- ripgrep 16.0.0（官方发布包内嵌版本串 `ripgrep 16.0.0 (rev 669cb4c755)`）
- 发布页：<https://github.com/BurntSushi/ripgrep/releases/tag/16.0.0>
- 许可：Unlicense 或 MIT 双许可，全文见同目录的 `COPYING`、`LICENSE-MIT`、`UNLICENSE`

## 平台目录

目录名与 Rust 发布目标的对应关系如下。Linux x64 使用官方的 musl 静态版本，
不依赖目标机器上的系统库。Linux ARM64 使用官方的 `unknown-linux-gnu` 版本，
它动态链接 glibc，官方没有为该平台提供静态版本。macOS 的两个版本依赖系统
自带的动态加载器。

| 目录 | Rust 发布目标 | 压缩包内的文件 |
| --- | --- | --- |
| `x64-win32/rg.exe` | `x86_64-pc-windows-msvc` | `ripgrep-16.0.0-x86_64-pc-windows-msvc/rg.exe` |
| `arm64-win32/rg.exe` | `aarch64-pc-windows-msvc` | `ripgrep-16.0.0-aarch64-pc-windows-msvc/rg.exe` |
| `x64-darwin/rg` | `x86_64-apple-darwin` | `ripgrep-16.0.0-x86_64-apple-darwin/rg` |
| `arm64-darwin/rg` | `aarch64-apple-darwin` | `ripgrep-16.0.0-aarch64-apple-darwin/rg` |
| `x64-linux/rg` | `x86_64-unknown-linux-gnu` | `ripgrep-16.0.0-x86_64-unknown-linux-musl/rg` |
| `arm64-linux/rg` | `aarch64-unknown-linux-gnu` | `ripgrep-16.0.0-aarch64-unknown-linux-gnu/rg` |

## 校验值

压缩包的 SHA-256 与 ripgrep 官方发布页公布的一致。解压出的可执行文件按字节
原样提交，Git 不做换行符转换。

| 压缩包 | 字节数 | SHA-256 |
| --- | --- | --- |
| `ripgrep-16.0.0-x86_64-pc-windows-msvc.zip` | 1782487 | `f418ae83e63046a94a7b5f3a44bf3a169f66e689164856ecee02547131c73931` |
| `ripgrep-16.0.0-aarch64-pc-windows-msvc.zip` | 1672586 | `3302ede09745d33ca2b287bf3c6434c54cb35c3b408a7d3a265939961add5a1a` |
| `ripgrep-16.0.0-x86_64-apple-darwin.tar.gz` | 1855282 | `aa9183b0e0bfac03c5818895ad18b75001c402d230063898abfe5a58cd413caa` |
| `ripgrep-16.0.0-aarch64-apple-darwin.tar.gz` | 1750703 | `5a145656d5067144001bfce6648767fd3254599aa736f1ffdb7fb907760b8ca1` |
| `ripgrep-16.0.0-x86_64-unknown-linux-musl.tar.gz` | 2230229 | `54268ab4643c00a290a29b0086066d64b3f56236dd805ec64629a86f9bd29fd0` |
| `ripgrep-16.0.0-aarch64-unknown-linux-gnu.tar.gz` | 1857628 | `0b0bddcfaf42be1f3c56bf929d70defd1a2d96f2577aecbd7029a3734ddb4740` |

| 可执行文件 | 字节数 | SHA-256 |
| --- | --- | --- |
| `x64-win32/rg.exe` | 4074496 | `a140ac0ec5346e6aa59e13bdb09f001237632bafcede54c13b885e08efcecf64` |
| `arm64-win32/rg.exe` | 3816448 | `ce4647f65e8b7470eff4915df928d4a1760b5f6ed0a35e24d3b1e28b5db61eb9` |
| `x64-darwin/rg` | 4223912 | `dabb6baa856f1c84690d87485618f536d13412fab097057390cce46988832cb4` |
| `arm64-darwin/rg` | 3833536 | `de3a7aa933fb5f2ddfcbf6043b4276fe59d0df08bc91d9003e64050e834e4b24` |
| `x64-linux/rg` | 5220648 | `a60f4ad2206cb0234c077d9789231fd8a0f9895ff2e2dbbb3d2c944dc14b2613` |
| `arm64-linux/rg` | 4400648 | `f27e3e91d65cb9c31bbc607444a9d315ad5657ac4f2794991832d5d1f9e8b2f7` |

## 重新获取

从上述发布页下载对应平台的压缩包，核对字节数和 SHA-256 后，按“平台目录”一表
取出可执行文件放入本目录。三个许可文件取自官方压缩包，仅将换行符统一为 LF。
