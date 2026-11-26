# CodeAgent V1 JSON Schema

`codeagent/v1/common/` 包含持久事件、实时信号、统一事件 Envelope 和错误对象。`codeagent/v1/client/` 包含 Session 和 Turn 写命令、审批决定及持久事件分页响应。

Schema 使用 Draft 2020-12。仓库内相对路径对应稳定的 `$id`。校验时先从发布包按 `$id` 注册 Schema，随后离线解析 `$ref`。如果校验器默认把 `format` 当作注解，需要启用格式断言才会校验日期时间和 URI 格式。游标的 Session 归属、int64 范围、序号对应关系及事件排序由服务端验证。

`client/` 的写命令含完整的资源标识。通过 HTTP 路径传递资源标识时，应从路径组装完整命令，再按 Schema 进行校验。

`client/ExportSession` 描述 HTTP 导出请求正文，会话标识由路径提供。`client/SessionExport` 区分短期确认挑战和下载回执。客户端须另行校验回执与原会话、版本和下载句柄的绑定。

`client/PluginRuntime` 描述在线插件选择状态。`client/PluginChange` 和 `client/PluginChangeReceipt` 定义升级、回滚和停用的两阶段请求与回执。客户端从 URL 取得插件标识与动作，并核对回执的修订、版本和完整包摘要。

`client/ServiceStatus` 描述本机服务的就绪状态、备份与运行观测。备份保留天数和最近一次只读备份恢复耗时是可选项。

`client/ManualHealthReport` 描述单次手动检查结果。消费端还需确认每个插件标识在本次报告中唯一。

`plugin/CertificationReport` 和 `plugin/CertificationReceipt` 定义离线发行认证的报告和回执。Schema 校验结构，打包工具重验签名 ZIP、工件与锁定环境绑定、报告原始字节摘要、认证权威签名及有效期。

现有服务端和本注册表之间仍需适配。持久事件投影使用 `payload_json` 和 `payload_digest`，Schema 使用事件类型对应的 JSON `payload`。错误响应可能返回空的 `request_id` 与 `instance`，Schema 要求有效的 `request_id`，允许省略 `instance`。现有简化创建请求和能力审批路由也需转换为完整命令。

在工作区根目录执行注册表结构和本地引用测试。

```powershell
python -B -m unittest discover -s commons/contracts/schemas/tests
```
