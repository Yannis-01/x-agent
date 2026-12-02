# Tool L0 实现与验收说明

本页仅保留本仓 Tool L0 的实现边界和验收说明。系统设计以 CodeAgentDesign 为准；Cordis 框架及其统一 API 文档、生成与分层门禁由独立 CodeAgent-Cordis 仓库维护，本页不恢复旧框架实现或接口清单。

### C1 共享身份与访问策略

共享类型位于 `core-contracts`。可信应用持有 `ToolAuthority` issuer；verifier 固定接受的 authority 域。caller、scope 和 capability 是进程内不透明对象，不能从模型参数反序列化。创建另一 authority 只能产生另一域的凭证，同 agent/session 标签重新铸造的 caller 是不同 owner；克隆保留原 owner。只读 `ToolCallerReference` 不能恢复为 caller 凭证。

scope 的父链只表达路由和注册继承，不授予 capability。可信调用方构造不可变 `ToolAccessPolicy`：没有 allow 集合表示不限名称，空 allow 集合拒绝全部，disallow 优先；所需通用 capability 必须全部具备。Runtime 不从角色、工具名或路由层级推导权限。

`ToolName` 及其构造返回的 `ToolRuntimeError` 是上述公开签名的最小闭包，错误为结构化枚举。此共享提交不发布注册、执行或领域 Service；各能力的真实消费者、代次接纳和请求上下文校验随对应实现一起交付。上述约束防止模型 payload 伪造和跨域误用，不隔离同进程任意恶意 Rust 代码。

现有回归验证 authority 隔离、路由继承、名称过滤与 deny 优先、caller 实例身份及名称合法性；compile-fail 回归验证 capability 不能从 JSON 伪造、只读 caller reference 不能恢复为凭证。设计依据为本地《详细设计-内核-工具与扩展-Tool-工具运行时》2026-12-02 通用化修订，读取版本 SHA-256 为 `23C12CD69898F7F38A31722407E195AFB312D65DCBD908FF98C61C87F9FDA85D`。
