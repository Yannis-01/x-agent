## Why

独立调用当前 Core 运行包时，即使配置文件开启解释、真实模型已产生 Bash 待审批请求，`permission.explain` 仍返回 `success=false`。现有实现把多个失败阶段合并成同一结果，完整服务测试也没有验证成功解释，无法证明 Server 的解释功能可交付。

## What Changes

- 根据隔离复现确认的失败阶段修正 Core 的解释请求链路，保留审批本身的授权语义。
- 保留 `success`、`explanation`、`error` 响应结构，使用固定且可区分的失败说明，避免把模型准备、调用、超时和回复解析混为一谈。
- 区分解释与 auto 模式分类调用的执行策略，将解释默认超时设为 480 秒，补充真实服务启动、真实审批 ID、实际模型出站请求的回归覆盖。
- 修正错误配置夹具，完善部署、验证及清理要求。

## Capabilities

### New Capabilities

- `permission-explanation-delivery`: 为真实工具审批提供可调用、可诊断、具有完整服务验证的 Server 风险解释接口。

### Modified Capabilities

无。主规格目录尚无该能力的归档规格。

## Impact

- Core 的权限文本生成适配器、审批解释服务、HTTP 适配及其测试。
- 保持现有 HTTP 路由、接口可见性和外部 DTO，仅通过现有 Server 接口验收。
- SDK 生成、接口公开和 TUI 接线均不属于本次范围；不修改 Cordis 框架，不更换现有 Tokio 运行时。
- 本次交付定位证据与设计，任务清单保持待实施状态。诊断输出与模型调用结果仅保存在忽略的 `tmp/` 或 `target/`。
