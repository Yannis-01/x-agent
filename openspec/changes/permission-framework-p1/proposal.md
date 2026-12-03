## Why

按最新业务要求，将动态权限框架与独立审批框架统一设计、同批开发和验收。权限模式构成必需裁决主干，规则是可移除的通用贡献；权限返回三态，外部调用方按需使用独立审批接口；工具侧接入不属于本次交付。

## What Changes

当前调整：上游权限事件契约尚未提供，暂停候选 PermissionCheck 的监听注册；内部编排、会话状态和 Ask 服务保留。事件、请求/返回、初始化、输入解析及审批衔接的不确定项统一标中文 TODO，真实接入不计为已完成。

- PermissionEvaluatePlugin 通过 Cordis 提供的扩展能力 组合一个必需模式与零到多个 PermissionPolicy，返回 Allow / Deny / Ask；规则实现其中一个通用扩展，核心不引用规则类型。
- 模式、策略、匹配器与 Always handler 通过 Cordis 声明扩展；业务目录只查询可用能力。规则数据通过版本化 update_permission_rules 更新，不修改编排器。
- 权限不依赖审批服务，不创建审批记录，不等待 Reply。
- PermissionApprovalPlugin 独立挂载、发布服务，负责 Ask 请求创建、状态管理、查询、Reply、等待及取消。
- 新审批本轮纯内存、跨重启失效，存储接口可替换；Reply 支持 Once / Always / Reject，Always 经业务效果扩展实现规则或模式授权。
- 始终允许的 handler、幂等效果任务、明确降级与不确定结果处理与两个插件一起开发；审批核心不直接写规则或切模式。
- 对外提供权限三态和独立审批服务契约；结果消费及工具执行由外部调用方负责。
- 输入解析由权限侧按需消费，不设强制适配器关卡；无工具自检、无沙箱授权点。
- 本批仅交付权限与 Ask 插件及其公共契约、业务桥接、测试和导读；工具侧实现与联合测试已按用户要求撤回。六种具体模式及产品旧链路迁移继续逐项设计。

## Capabilities

### New Capabilities

- `permission-framework`: 必需模式、可选规则与三态裁决。
- `approval-service`: 独立 Ask 请求管理、Reply 与结果等待。
- `permission-rule-extension`: 规则作为可撤销通用评估扩展，支持运行中规则事务和匹配器扩展。

### Modified Capabilities

无。此草案不表示现有产品链路已经迁移。

## Impact

公共 DTO/Trait 归 core-contracts，类型化 Service 和 Cordis 事件归 core-services。外部调用方可独立使用公共审批 Service；权限不依赖审批，审批不依赖具体权限模式或规则。

两个独立 Cordis 插件先归现有 authorization_and_approval L2 的唯一 crate：PermissionEvaluatePlugin 与 PermissionApprovalPlugin 分别声明业务服务和回调，基座管理加载、替换、卸载及资源清理。实现位于 permission/、ask/，业务 Always 适配器位于 ask_effects/；不新增 L2/crate 或改冻结逻辑清单。

现有 Gateway、RuntimeApprovalService/Turn 检查点恢复链、同步工具目录仍有生产调用方，保留原行为和回归。本次不修改工具实现，不迁移现有产品调用。保留其他独立未完成的 change。

运行时边界：注册所有权、服务发布身份、引用有效性、在途调用与任务管理归 Cordis；业务不自建控制句柄、服务许可或后台任务管理器。已接受效果的受管执行等能力须先确认，缺口另列基座任务。
