# 产品宿主示例

`product_host.rs` 是最小的第二宿主示例：它引入默认 AgentCore 装配，通过 `HostAssembly` 追加一个产品插件、按 ID 替换一个服务阶段挂载的默认插件，并产出独立二进制。

## 默认 `codeagent` 与产品宿主的关系

- 默认 `codeagent` 二进制由本仓的 `apps/server`（包名 `codeagent-core`）构建，使用 AgentCore 的 `core-bootstrap` 默认装配计划，不追加产品插件。
- 产品宿主在自己的产品仓中引入 `core-bootstrap` 与所选插件实现，复制本示例的装配代码，把自己的插件追加到同一份默认计划，然后编译为自己的制品。
- 两者共用同一套运行内核、默认插件与契约；差别只在组合根提交的扩展和最终二进制名称。产品宿主不得另建 agent loop，也不得绕过组合根创建插件实例。

## 在产品仓中复制与打包

1. 在产品仓创建自己的 bootstrap crate（设计文档中的 `product-bootstrap`），依赖 `core-bootstrap`、产品插件实现和 `cordis-rs`。
2. 把本示例中的 `ProductMarkerPlugin`、`MountProductMarker` 和 `main` 里的装配逻辑复制到该 crate；产品插件可以来自产品仓自己的 crate。
3. 按产品需要选择钩子时机：`with_pre_assembly` 在默认运行插件之前执行，`with_post_assembly` 在默认运行插件、声明式 Hooks 与设备凭据之后执行。
4. 需要替换默认实现时使用 `with_replacement(default_plugin_id, mount)`：open 阶段已挂载的默认插件在 open 阶段末尾替换；服务阶段才挂载的默认插件在服务阶段全部默认插件挂载完成之后、开始接纳请求之前替换。
5. 在产品仓把该 crate 的入口声明为二进制目标，用产品构建链路编译并发布，同时沿用与 AgentCore 一致的依赖锁定。

运行本仓示例：

```sh
cargo run -p core-bootstrap --example product_host --locked
```

示例使用临时数据目录和 `127.0.0.1:0`，启动后打印实际监听地址，等待 Ctrl+C（Unix 还支持 SIGTERM）后干净关停。设置 `PRODUCT_HOST_EXIT_AFTER_SECS=2` 可让示例在指定秒数后自动退出，便于无人值守验证。

## 当前限制

- 现有公开接口支持在默认装配计划前后追加插件，也支持用 `HostAssembly::with_replacement(default_plugin_id, mount)` 按 `plugin_id` 替换默认插件实现。open 阶段已挂载的默认插件在 open 阶段末尾替换；服务阶段才挂载的默认插件在服务阶段全部默认插件挂载完成之后、开始接纳请求之前替换。两趟结束后仍未匹配的 ID 会使启动失败，并在错误中包含该 ID。
- 替换会先卸载默认实现，再运行宿主挂载钩子；替代实现必须发布原插件对外的服务，依赖它的插件由运行内核按既有机制重新解析或重启。
- 不能删除默认计划中的必需条目，也不能关闭依赖检查、跳过就绪屏障或在就绪后追加条目。
- `HostMount` 只能通过 `AssemblyContext` 挂载受信任插件、读取 `state()` 与 `data_dir()`，不能直接访问 bootstrap 私有运行时。
