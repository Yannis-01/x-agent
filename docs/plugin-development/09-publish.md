# 09 · 打包和发布

本章只适用于第三方动态包。`hello` 和 `greet-tool` 是进程内示例，不能按本章直接安装。

1. 建立 `plugin-draft`，放置真实目标平台的 Worker 二进制或 Wasm 制品，以及 `manifest.yaml` 和清单引用的 Schema 文件。核对能力、权限、Host API、协议版本与制品摘要。字段以[制品与清单要求](../operations-and-delivery.md#动态插件发布)和宿主校验为准。
2. 从仓库根目录运行以下命令。`PLUGIN_PUBLIC_KEY_HEX` 和 `KEY_ID` 是需要替换的占位符。执行 `prepare` 后，由发布者使用 Ed25519 私钥对生成的原始消息签名，保存原始 64 字节到 `plugin.sig`，再执行 `assemble` 和 `verify`。

```sh
cargo run --locked -p codeagent-plugin-extension-management --bin codeagent-plugin-pack -- prepare plugin-draft plugin.signing-message
cargo run --locked -p codeagent-plugin-extension-management --bin codeagent-plugin-pack -- assemble plugin-draft plugin.sig PLUGIN_PUBLIC_KEY_HEX plugin.zip
cargo run --locked -p codeagent-plugin-extension-management --bin codeagent-plugin-pack -- verify plugin.zip KEY_ID PLUGIN_PUBLIC_KEY_HEX
```

3. 使用已受目标服务端发行信任的发布密钥。源码构建通过编译时 `CODEAGENT_PLUGIN_TRUSTED_KEYS` 注入信任列表（`[{"key_id":"...","public_key_hex":"..."}]`）；未配置的构建不会信任任何包。停止目标实例后，从仓库根目录在专用测试数据目录演练安装（`TEST_DATA_DIR` 替换成实际路径）：

```sh
cargo run --locked -p codeagent-core --bin codeagent-core -- install-plugin --data-dir TEST_DATA_DIR --package plugin.zip
```

4. 安装成功不等于路由已启用：按目标实例配置选择插件、启动并从真实客户端验证健康状态和端到端调用。正式发行还要按[运维与交付](../operations-and-delivery.md)检查版本认证、信任与回退要求。

## 每一步的验收与失败定位

| 阶段 | 成功证据 | 失败时先检查 |
| --- | --- | --- |
| `prepare` | 生成待签字节文件 | 清单、制品和引用文件是否完整，摘要是否匹配 |
| `assemble` / `verify` | ZIP 通过独立验证 | 公钥和 `key_id` 是否对应，签名是否为原始 64 字节，签名后草稿是否被修改 |
| 离线安装 | 命令返回 `installed` 或 `already_installed` 及 receipt | 构建时信任列表、目标数据目录、服务是否已停止 |
| 启动并选路 | 客户端的一次真实调用命中该能力并成功 | 当前启用配置、候选健康、依赖和授权 |

已有通过宿主测试的制品与发布密钥才可以执行完整流程。本章不提供通用 manifest 或可安装 ZIP；它们必须和具体宿主能力、平台及部署信任配置一致。
