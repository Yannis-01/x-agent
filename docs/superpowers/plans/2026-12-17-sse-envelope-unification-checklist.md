# SSE 事件总线统一 — 执行清单（v3，通俗版）

> 生成日期：2026-12-17。v3 按 master 现状对齐：bootstrap 已拆分出 bootstrap-runtime 等子 crate（引用路径已更正）；master 上已合入少量「各契约自定义信封 + 旧闭包」的事件（todo、task.*、lsp 等），统一目标不变。
> **全部改动直接做在 master**；其他本地分支（含 worktree）已有的提交和未提交修改一概不引用、不合并，master 从零开始。
> 执行方式：一项一个独立 commit；能并行的地方派 subagent（见「并行策略」）。上一项不绿不开下一项。

## 一、先看懂几个词

| 词 | 意思 |
|---|---|
| 信封（EventEnvelope） | 给事件套的统一外包装：编号（uuid，全世界唯一，防重复）、事件名、时间、发到哪个会话/工作区、可见范围、货物（payload = 业务数据）。 |
| 注册（EventMapping） | 插件开工时到登记处说一句：「我要发某某事件，实例级发 / 全局发」。登记了才准上总线。 |
| 发布键 | 账本里的防重码，`{信封编号}:{接收者}`。同一条事实发两遍，账本只记一次。 |
| 账本（journal） | 磁盘上的事件流水账。断线重连后按它补发。 |
| wire（对外格式） | 客户端真正收到的样子。只在 SSE 发送前翻译，账本里不存。 |
| 双轨 | 新旧两条路同时开。因为防重码一样，同一条事实两条路都走一遍，账本也只记一次。所以换轨可以慢慢换，不会出重复事件。 |

## 二、现状一句话

写入侧有四个门进总线：**A** 插件映射（约 45 处调用）、**B** 总线自挂监听（agent-runtime 8 条）、**C** 内核接缝（kernel 5 条）、**D** 直写口（进程级 4 条 + hook 2 条 + CatalogUpdated）。

要修的是**第五个门**：插件装信封 → emit → 总线监听 → 原样落账。先把它打通，然后四个旧门的东西依次搬进来，最后旧门全封死。

（master 现状补充：todo、task.*、lsp 等少量事件已经改成了「各契约自定义的信封类型 + 旧闭包投影」——信封类型正在碎片化。统一目标仍是 core_domain_events 的 `EventEnvelope<Value>`，这些事件在 M9 换到统一信封即可，Args 结构已就位。）

## 三、开工前要拍板的三个决定

| # | 决定 | 建议 |
|---|---|---|
| D1 | 会话没绑定（收件人不存在）时怎么办 | 静默丢弃 + 记一笔警告。ingress 8 条现在就是静默的；报错只留给伪造信封和篡改。落在 M2。 |
| D2 | 8 个 agent-runtime 事件的类型定义在外部仓 CodeAgentContracts | 本仓加 `envelope_typed` 注册形态，映射内擦除成 Value，不改外部仓。目标 10（只动本仓 master）基本已定了这个选择。落在 M6。 |
| D3 | `parent_session_id`（子代理事件发回父会话）放哪 | 信封 meta 带，或发布器从 properties 提取。必须在 task-jobs 搬家前定。落在 M8。 |

## 四、施工顺序（一项 = 一个 commit）

### 第一步：修通第五个门（M1–M7，必须按顺序，不并行）

- [x] **M1〔Feature〕登记处升级（注册器形态）**
  - 做：新增 `EventDelivery`（`Instance` 实例级 / `Global` 全局发，目标 8）；`PublicEventPublisher` 增加 `publish_envelope(信封, delivery)` 发布口；`EventMapping` 新增 `envelope(delivery)` 注册形态——只登记「这个事件发 SSE + 发送范围」，要求事件 `Args = EventEnvelope<Value>`（core_domain_events 的统一信封）。收到事件后：信封可见性不是 Public 就静默跳过，否则把信封连同登记的发送范围原样交给发布口。
  - 不做：不动真实发布器（M2 做）、不动任何业务插件、不动账本、**不给 Notification 加字段**（新旧两条发布口并存，旧路一字不改）。
  - 完成：新单测过（登记即声明：公开信封原样进发布口并带声明的范围；非公开信封静默跳过）+ `cargo check --workspace --all-targets --locked`。

- [x] **M2〔Feature〕新门的落账方式（发布器）**
  - 做：真实 `Publisher` 实现 `publish_envelope`：路由完全从信封推导（有 session_id → 该会话；只有 workspace → 工作区广播；都没有 → 进程）；发布键 `{编号}:{接收者}`，`EventAppendInput` 带信封落账，不消耗旧序号。`Global`（目标 8）：一条全局记录 + 每个已绑定工作区各一条（同一编号，防重码带接收者互不冲突）；`Instance`：只按信封路由。旧 `publish(Notification)` 路径原样不动。
  - D1 在此落定：未绑定会话静默丢弃 + 警告计数。
  - 不做：不动写队列、不动账本、不加日志字段。
  - 完成：单测全绿（信封透传 / 伪造或篡改拒绝 / 全局扇出 / 未绑定静默 / 旧路保持）。

- [x] **M3〔Other〕新旧账本混读守护测试**
  - 做：旧记录（无信封）和新记录（有信封）读出来对外完全一样，只有编号允许不同。test-only commit。
  - 意义：后面每批搬家的「没跑偏」测量仪。

- [ ] **M4〔Feature〕旧路防重码统一**
  - 做：ingress 落账键从裸编号改成 `{编号}:{接收者}`（8 条都是单收件人，行为不变）。
  - 意义：M6 双轨防重复的前提，不做则双轨期同一条事实落两账。

- [x] **M5〔Feature〕实时预览接口搬家**
  - 做：映射框架加进度回调，接住原来 ingress 的实时预览；用测试事件验证，不动生产事件。
  - 顺序硬约束：必须在 M6 之前，否则 M7 拆监听时预览断链。

- [x] **M6〔Feature〕8 个信封事件上新路（双轨期）**
  - 做：agent-runtime 插件注册 8 条信封映射；总线自挂监听先留着。同编号双写自动去重 → 对外输出不变。
  - D2 在此落定。
  - 完成：新增「双轨零重复」测试（同一事件分发后账本恰 1 条）+ agent-runtime 现有集成测试全绿。

- [x] **M7〔Feature〕拆旧轨**
  - 做：删总线的 8 个自挂监听，实时预览由 M5 的挂点接管。
  - 完成：与 M6 同测试数据账本记录完全一致；**逐 token 性能压测不回退（不绿不许提交）**。

  → 到这里，第五个门是唯一在跑的信封路。以下全是搬家。

### 第二步：搬家（M8 决定 + M9 按域搬，可并行）

- [x] **M8〔Doc〕一行决定：parent_session_id 放哪（D3）**
  - 决定：父会话身份放**业务载荷**（properties 携带，如 task-jobs 的 `routing.parent_session_id`），读侧 conversions 按需注入 `parentSessionID`；信封路径不使用账本记录层的 `parent_session_id` 字段（该字段留给旧记录）。
  - 依据：远端 a85407403 先例——会话生命周期事件把 `parent_session_id`/`parent_type` 放载荷、wire 翻译带出 `parentID`/`parentType`，客户端字段已在 core-wire 声明。
  - 迁 task-jobs / agent-coordination 时：载荷已带 parent（routing 字段），只需在 conversions 的 task.* 条目里补 `parentSessionID` 注入，wire 输出与迁移前一致。

- [x] **M9〔Feature ×12 域〕旧事件搬家（约 45 处调用）**
  - 一个业务域一个 commit。每条四件事：Args 改信封、emit 前装信封（编号 uuid v7 + 时间，照 `crates/core/plugins/tools-and-extensions/hook-management/src/plugin/hook_envelope.rs` 的写法）、注册改新形态、整形函数登记到 conversions 表。
  - 已带自定义信封的事件（todo、task.*、lsp、agent-runtime 的 task_notification）：Args 结构已就位，只需把信封类型换成统一的 `EventEnvelope<Value>` 并把注册改成 `envelope(delivery)` 形态。
  - 顺序：先搬不依赖 parent_session_id 的域；task-jobs、agent-coordination 最后（需 D3）。
  - 不做（跑偏高发区）：不改载荷内容、不改事件名、不合并事件、不重构插件。
  - 完成：该域测试全绿 + 混读守护测试绿 + **wire 帧与搬家前逐字节一致**。
  - 域清单（搬一个勾一个）：
    - [x] permission-approval（4 条）
    - [x] permission（3 条）
    - [x] session-management（约 20 条）
    - [x] agent-runtime（1 条）
    - [x] execution-plans（1 条）
    - [x] session-controller（1 条）
    - [x] language-service（1 条）
    - [x] mcp（2 条）
    - [x] tool-ask-user（3 条）
    - [x] tool-task-list（1 条，todo.updated）
    - [x] task-jobs（3 条，需 D3）
    - [x] agent-coordination（5 条，需 D3）

### 第三步：封旧门 + 上锁（M10–M11）

- [x] **M10〔Feature ×3〕旁路退役（必须在 M9 之后）**
  - 三个独立 commit，可并行：
    - [x] hook 2 条：runner 改 emit 信封（三件套残余待收口删除——core-runtime-services 模块、sdk-integration 接线、bootstrap 装配）；
    - [x] 进程级直写口 3 处 + 配置域补遗（global.config.updated 迁 Global）：全部信封化（`bootstrap-runtime/src/service/startup.rs`、`bootstrap-runtime/src/lib.rs`、`bootstrap-runtime/src/service/serving.rs`，行号以迁移时实际定位为准）。注意：按目标 8 新语义，这些原「只全局」的事件也会进实例流，搬时逐个确认是否符合预期；
    - [x] kernel 5 条：白名单投影器保留在 emit 前（它是策略不是通道）；发布接缝改走作用域绑定（binding.publish_input → PublicEventRequested cordis 事件 → 总线桥接），不再直连总线服务；`EventAppendError` 补 PublicationConflict/PublicationExpired 精确分类替代直写 journal 的诊断探测；JournalPublicationBus 移入 tests/support（测试专用）。
  - 不做：不动外部仓的 EventSink 接口。

- [x] **M11〔Feature〕拆脚手架 + 上门禁**（发布器旧序号路径已删：外部仓 AgentContracts 4af069b/7a08f2c 补齐 serde 与精确错误分类，session-management 9 条旧闭包投影迁 envelope_typed；Notification/NotificationScope/EventMapping::new/many/Publisher::publish 一并删除）
  - 做：删发布器旧序号路径（所有事件都走信封后）；`sse_boundaries` 的 FORBIDDEN 名单加 `SsePublicationBus`、`RuntimePublicEvents`、直写口符号；加脚本检查「wire 转换逻辑不出现在 conversions 之外」。
  - 跨仓跟进（单列，不在本计划内做）：`EventAppendInput` 的信封字段从「可空」变「必填」要改外部契约仓——本计划先用门禁锁死「生产代码必须带信封」，类型收紧另开跟进项。

## 五、并行策略（效率优先）

- 必须串行：M1 → M7 是一条链，一步依赖一步，不并行。
- 可以并行：M9 的 12 个域（不同 crate、互不相干）、M10 的三个旁路。
- 撞车点只有一个：`conversions/mod.rs` 的登记表是公共文件。并行子代理各自把整形函数写进 `conversions/` 下自己的新文件，**登记表那几行由主会话串行收口**，避免同文件互踩。
- 每个并行子代理拿到的东西：本文对应条目 + 红线 + 完成标准；commit 由主会话统一审查后落。

## 六、每个 commit 的统一规矩

- 提交前跑齐三件：`cargo check --workspace --all-targets --locked`、`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`。
- 标题 `[Feature]/[Bug]/[Doc]/[Other] 一句话描述`，正文按 `.gitmessage` 模板，结尾 `Co-Authored-By: Claude Code <noreply@anthropic.com>`。
- 上一项不绿不开下一项；M6 → M7 之间是最安全的停顿点（双轨可以长期挂着）。
- 跑偏三个标准形态，见到就停：① 顺手改载荷/事件名；② 把搬家做成重设计；③ 提前封旧门。

## 七、红线（任何 commit 里都不许破）

1. 老客户端 wire 输出逐字节不变。
2. 新旧账本记录混在一起读，对外输出一致。
3. 写队列 / 账本核心不动。

---

## 目标项（用户目标，持续追加）

1. 所有走 SSE 的事件统一装 `EventEnvelope<Value>`。
2. EventMapping 只是注册器：注册 = 声明这个事件要发 SSE。
3. 路由全局一条规则、从信封推导，插件不再写路由代码。
4. 幂等交给信封编号，发布键 `{编号}:{接收者}`；同一条事实重发不重复落账。
5. 迁移顺序：先让已是信封格式的事件（ingress 8 条）走新路径，旧的依次搬家。
6. 每个事项独立成一个 commit，可单独验收、可回滚；任何时刻仓处于全绿状态。
7. 红线：老客户端 wire 输出逐字节不变；新旧账本读侧一致；写队列 / 账本核心不动。
8. EventMapping 注册时定义这个事件是全局发还是实例级发；全局发的，每个实例级也会发一遍。
9. 写队列 / journal 都用 `EventEnvelope<Value>` 存储和传输；wire 事件转换逻辑只允许在 `D:\Sunmao\CodeAgentCore\crates\core\plugins\interfaces-and-services\sdk-integration\src\plugin\sdk_event_adapter\conversions\mod.rs` 注册，SSE 发送前转换。
10. 所有更改都在 master 分支上做。

（在此追加新目标）
