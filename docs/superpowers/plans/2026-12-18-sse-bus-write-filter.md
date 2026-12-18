# SSE 总线"落盘前过滤器"实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**目标:** 在 SSE 事件总线的唯一写路径上加一层可注册的过滤器——事件在写进账本(journal)之前先过一道闸,命中条件的直接丢弃,不落盘。

**架构:** 不改任何发布方和读侧。所有要落盘的事件本来就都挤一条独木桥(进程唯一写队列 → 写线程批量刷盘),过滤器就加在刷盘前的最后一站 `commit_batch` 里。注册面仿照现有的 `add_listener`,谁想过滤谁注册一个函数。

**技术栈:** Rust;`serde_json::Value` 做载荷判断;错误变体加在契约仓(core-contracts,走 `[patch]` 本地联调)。

**Spec:** 本计划自带设计依据(见"背景"与"全局约束"两节),无独立 spec 文档。

---

## 背景:事件现在是怎么落盘的(大白话)

今天所有公开事件的写路径已经收口成一条线,"一次发布,总线接收侧落盘":

```
业务插件(权限/会话/agent-runtime/team/MCP/LSP…)
   ↓ publish_envelope(发布端口,交出完整信封)
宿主作用域绑定 publish_input(把发布排进——)
   ↓
进程唯一写队列(BoundedQueue,有背压)
   ↓ writer_loop 线程批量取件 
commit_batch(一次锁、一次刷盘)
   ↓ journal.append_batch   ← 账本落盘,事件从此有了事实 id {journalId}:{seq}
```

关键事实:

- **每个写队列条目就是一个事件**:`BatchAppend { workspace, publication_key, issued_at, input: EventAppendInput }`,而 `EventAppendInput` 里有 `event_type`(事件类型名)、`session_id`、`payload`(完整业务载荷 JSON)、`envelope`(信封路径时是完整信封:uuid/type/visibility/timestamp/source/session/workspace/properties/meta/version)。字段定义见 `crates/common/event-journal/src/lib.rs:273` 和 `D:/Sunmao/AgentContracts/crates/core-contracts/src/sse_event.rs:108`。
- **`payload`/`properties` 是 `serde_json::Value`**,所以"有没有某参数、参数什么类型、什么格式"三类判断都是现成能力:`get("字段名")` 查存在、`as_str()/as_u64()/as_bool()` 查类型、`starts_with()/contains()/parse::<u64>()` 查格式;嵌套字段用 `pointer("/a/b")`。要正则才需要加 `regex` 依赖。
- 代码位置:`enqueue`(入队)在 `crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sse_event_bus/bus.rs:176`;`writer_loop` 在 bus.rs:247;`commit_batch` 在 bus.rs:274;真正落盘的 `journal.append_batch(requests)` 在 bus.rs:296。
- 唯一的"旁路"是 previews(`service.rs:169` 的 `preview_text`,发实时预览帧)——它**本来就不落盘**,不经过本机制。如果你的目标是"客户端看不到某事件",previews 要另行处理;目标是"不落盘"则与本机制无关。

## 全局约束(每条任务都默认遵守)

1. **落盘前丢弃 = 永久不存在**。这条事件对所有订阅者、重放、断线恢复都不存在。`stream_reset` 的契约是"客户端重载业务状态"——过滤掉承载业务状态的事件(agent.idle、session.completed 之类)会让客户端重载出错误状态。所以过滤器只该拦"整类本来就不该进总线"的事件(噪音/敏感/调试),不要当"某条流不想要"用——那是读侧 workspace/EventView 路由的事。
2. **`Ok(receipt)` = 已落盘且有事实 id,这条不变式不许破坏**。被过滤的事件没有事实 id,回执必须是 `Err(EventAppendError::Filtered)`(新变体),不造假回执、不沉默吞掉(同步等回执的发布方会悬挂)。
3. **过滤器跑在写线程上**:必须快(先按 `event_type` 圈范围再查参数,`serde_json` 的 `get` 是 O(1) 哈希查找)、只读、不阻塞。**过滤器 panic 视为放行**(fail-open):过滤器坏了不能连累事件丢失。
4. **日志红线**:拦下事件时只允许记固定一句话加 `event_type`/`workspace` 属性,**禁止把载荷内容写进日志**(仓库日志规范)。
5. **读侧、三端客户端、wire 契约零改动**;本机制只动写侧。
6. **过滤看到的字段是"写入侧/领域形态"**(snake_case,如 `request_id`),不是客户端看到的 wire 形态(`requestID`,那是读侧翻译之后的事)。按客户端字段名过滤会扑空。
7. **跨两个仓**:错误变体加在契约仓 fork(`D:/Sunmao/AgentContracts`,经根 `Cargo.toml` 的 `[patch]` 联调生效);其余改动都在本仓。契约仓改动同样遵循它自己的提交规范。
8. 每个任务提交前跑 `python -B scripts/check_test_layout.py`;收尾任务跑全量门禁。

## Review Focus(最容易咬人的五类输入,及钉死它们的测试)

1. **过滤器 panic** → 事件必须放行,不能因过滤器缺陷丢数据。测试:Task 3 的 panic 过滤器用例。
2. **同步等回执的发布方**(`append_with_observer` 内部走 `enqueue_and_wait`)→ 必须收到 `Err(Filtered)`,不能悬挂。测试:Task 2 的主用例本身走的就是这条同步路径。
3. **整批全被过滤** → `committed = 0`、账本零记录、每条都拿到 `Err(Filtered)` 回执。测试:Task 3 的全批丢弃用例。
4. **写线程启动之后才注册的过滤器** → 照样生效(过滤器列表用 `RwLock` 每批重读,和现有 `listeners` 同款)。测试:Task 3 的热注册用例。
5. **被过滤的事件重发** → 再次被拦(还没有事实,谈不上去重命中),账本序列号不空洞。测试:Task 2 主用例断言放行事件拿到 `{journalId}:1`(序列 1,前面被滤的没占号);Task 3 重发用例。

---

### Task 1: 契约仓加 `EventAppendError::Filtered` 变体

**Files:**
- Modify: `D:/Sunmao/AgentContracts/crates/core-contracts/src/sse_event.rs:17`(`pub enum EventAppendError`)

**Interfaces:**
- Consumes: 无(纯声明)。
- Produces: `EventAppendError::Filtered`——后续所有任务回执用的错误变体。本仓经 `[patch]` 直接可见,不需要改依赖声明。

- [ ] **Step 1: 在枚举里加变体**

在 `Retired` 等变体之后加(带 thiserror 文案,风格对齐现有变体):

```rust
/// 被写侧过滤器拦下,未落盘。
#[error("publication rejected by a write filter")]
Filtered,
```

- [ ] **Step 2: 本仓验证变体可见**

Run: `cd D:/Sunmao/CodeAgentCore && cargo check -p codeagent-plugin-sdk-integration`
Expected: 编译通过(变体还没人用,不报警告;`agent_kernel_sink.rs` 的 `map_append_error` 有 `_` 通配臂,不会因新变体编译失败)。

- [ ] **Step 3: 在契约仓提交**

按契约仓自己的提交规范提交这一个文件。标题建议 `[Feature] 事件追加错误增加 Filtered 变体`。

### Task 2: 总线过滤器——注册面 + 落盘前拦截 + 回执

**Files:**
- Modify: `crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sse_event_bus/bus.rs`(结构体字段约 :54-57、构造约 :82 与 :106、注册面仿 :141、`writer_loop` 签名 :247、`commit_batch` :274-296)
- Modify: `crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sse_event_bus.rs`(导出 `WriteFilter`,仿现有 :18 一排 re-export)
- Test: `crates/core/plugins/interfaces-and-services/sdk-integration/tests/unit/plugin/sse_event_bus/bus.rs`(已有 `mod bus_tests` 接线,bus.rs 尾部 `#[cfg(test)] #[path = ...]`)

**Interfaces:**
- Consumes: Task 1 的 `EventAppendError::Filtered`。
- Produces:
  - `pub type WriteFilter = Arc<dyn Fn(&BatchAppend) -> bool + Send + Sync>;`(**返回 true = 放行落盘,false = 拦下**)
  - `EventBus::add_write_filter(&self, filter: WriteFilter)`(pub,仿 `add_listener`)
  - `EventBus` 新字段 `write_filters: Arc<RwLock<Vec<WriteFilter>>>`,构造时创建,`Arc` 克隆传入 `writer_loop`,`writer_loop` 再传 `commit_batch`(与现有 `listeners` 的穿参方式完全同款)

- [ ] **Step 1: 写失败测试**

在 `tests/unit/plugin/sse_event_bus/bus.rs` 追加(搭 existing 测试同款 harness):

```rust
#[test]
fn write_filter_rejects_matching_publications_before_persist() {
    let bus = EventBus::new(Default::default()).unwrap();
    let journal_id = bus.journal().identity();
    bus.add_write_filter(Arc::new(|request: &agent_event_journal::BatchAppend| {
        request.input.event_type != "noise.debug"   // 噪音类型一律拦下
    }));
    // 命中被拦:同步回执拿到 Err(Filtered),事实 id 不存在
    let filtered = bus.append_with_observer(
        None, "noise-1".into(), now_nanos(),
        EventAppendInput::new("noise.debug", None, serde_json::json!({})), None,
    );
    assert!(matches!(filtered, Err(EventAppendError::Filtered)));
    // 未命中的照常落盘
    let kept = bus.append_with_observer(
        None, "kept-1".into(), now_nanos(),
        EventAppendInput::new("process.updated", None, serde_json::json!({"n": 1})), None,
    ).unwrap();
    assert_eq!(kept.event.id, format!("{journal_id}:1")); // 被滤的没占序列号
    let records = bus.journal().read(&EventView::global(None), 0, 64).unwrap().records;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].event.r#type, "process.updated");
}
```

`now_nanos()` 用现有测试同款 `time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64`(文件里已有先例,直接抄;若文件里没有就内联写)。两条发布的 `publication_key` 必须不同,避开同键去重干扰。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-sdk-integration --lib sse_event_bus::bus`
Expected: FAIL,`no method named add_write_filter`。

- [ ] **Step 3: 实现**

四处改动,全部仿 `listeners` 的既有写法:

1. bus.rs 顶部:`pub type WriteFilter = Arc<dyn Fn(&BatchAppend) -> bool + Send + Sync>;`,doc 注释写明 true=放行/false=拦下、panic 由调用侧兜底放行、谓词跑在写线程须快且只读。
2. `EventBus` 加字段 `write_filters: Arc<RwLock<Vec<WriteFilter>>>`;`new_with_generation` 里和 `listeners` 一样初始化,并把 `Arc` 克隆传进 `writer_loop` 的启动参数(bus.rs:106 附近)。
3. `writer_loop`/`commit_batch` 签名各加一个 `write_filters` 参数(类型抄 `listeners` 参数的写法);`commit_batch` 里 `journal.append_batch` 之前,把现在的"逐条搬进 requests"循环改成:

```rust
let filters = write_filters
    .read()
    .unwrap_or_else(|poisoned| poisoned.into_inner()); // 每批读一次,不在条目内重复拿锁
for entry in entries {
    let keep = filters.iter().all(|filter| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| filter(&entry.request)))
            .unwrap_or(true) // 过滤器 panic 视为放行:过滤器缺陷不能丢事件
    });
    if !keep {
        tracing::warn!(target: "codeagent_sse_event_bus",
            event_type = %entry.request.input.event_type,
            "publication_filtered_by_write_filter"); // 只记类型,禁记载荷
        reply(entry.reply, Err(EventAppendError::Filtered));
        continue; // 不进 requests、不计数、不触发 on_commit 观察者
    }
    requests.push(entry.request);
    replies.push((entry.reply, entry.on_commit));
}
```

4. `add_write_filter` 注册方法(仿 `add_listener` 的锁写法);`sse_event_bus.rs` 里随现有那排导出 `WriteFilter`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-sdk-integration --lib sse_event_bus::bus`
Expected: PASS(新旧用例全绿)。

- [ ] **Step 5: 提交**

只提交 `bus.rs`、`sse_event_bus.rs`、单测文件。标题建议 `[Feature] 总线写路径增加落盘前过滤器`,提交信息按 `.gitmessage` 模板六字段。

### Task 3: 过滤器边界加固(panic / 全批 / 热注册 / 重发)

**Files:**
- Test: `crates/core/plugins/interfaces-and-services/sdk-integration/tests/unit/plugin/sse_event_bus/bus.rs`
- Modify: 仅当测试暴露缺陷时才动 `bus.rs`(Task 2 的实现应已覆盖,本任务验证)

**Interfaces:**
- Consumes: Task 2 的 `add_write_filter`/`Filtered`。
- Produces: 无新接口,行为被测试钉死。

- [ ] **Step 1: 写四个失败/通过待定的边界测试**

同文件追加(风格同 Task 2):

```rust
#[test]
fn panicking_write_filter_fails_open() {
    let bus = EventBus::new(Default::default()).unwrap();
    bus.add_write_filter(Arc::new(|_| panic!("broken filter")));
    let receipt = bus.append_with_observer(
        None, "panic-1".into(), now_nanos(),
        EventAppendInput::new("process.updated", None, serde_json::json!({})), None,
    );
    assert!(receipt.is_ok()); // panic 视为放行,事件不丢
    assert_eq!(bus.journal().read(&EventView::global(None), 0, 64).unwrap().records.len(), 1);
}

#[test]
fn fully_filtered_batch_commits_nothing() {
    let bus = EventBus::new(Default::default()).unwrap();
    bus.add_write_filter(Arc::new(|request| request.input.event_type != "noise.debug"));
    for index in 1..=2 {
        let receipt = bus.append_with_observer(
            None, format!("noise-{index}").into(), now_nanos(),
            EventAppendInput::new("noise.debug", None, serde_json::json!({"i": index})), None,
        );
        assert!(matches!(receipt, Err(EventAppendError::Filtered)));
    }
    assert_eq!(bus.journal().read(&EventView::global(None), 0, 64).unwrap().records.len(), 0);
}

#[test]
fn filter_registered_after_writes_still_applies() {
    let bus = EventBus::new(Default::default()).unwrap();
    let first = bus.append_with_observer(
        None, "before-1".into(), now_nanos(),
        EventAppendInput::new("noise.debug", None, serde_json::json!({})), None,
    );
    assert!(first.is_ok()); // 注册前照常落盘
    bus.add_write_filter(Arc::new(|request| request.input.event_type != "noise.debug"));
    let second = bus.append_with_observer(
        None, "after-1".into(), now_nanos(),
        EventAppendInput::new("noise.debug", None, serde_json::json!({})), None,
    );
    assert!(matches!(second, Err(EventAppendError::Filtered))); // RwLock 每批重读,晚注册也生效
}

#[test]
fn republishing_filtered_event_is_filtered_again() {
    let bus = EventBus::new(Default::default()).unwrap();
    bus.add_write_filter(Arc::new(|request| request.input.event_type != "noise.debug"));
    for _ in 1..=2 { // 同 key 同载荷重发:没有事实可命中去重,再次被拦
        let receipt = bus.append_with_observer(
            None, "retry-1".into(), now_nanos(),
            EventAppendInput::new("noise.debug", None, serde_json::json!({})), None,
        );
        assert!(matches!(receipt, Err(EventAppendError::Filtered)));
    }
    assert_eq!(bus.journal().read(&EventView::global(None), 0, 64).unwrap().records.len(), 0);
}
```

- [ ] **Step 2: 跑测试**

Run: `cargo test -p codeagent-plugin-sdk-integration --lib sse_event_bus::bus`
Expected: 全 PASS。任何一条 FAIL 都说明 Task 2 实现有洞,回 bus.rs 修(修法已被测试钉死),不要改测试迁就实现。

- [ ] **Step 3: 提交**

只提交单测文件(及可能的 bus.rs 修正)。标题建议 `[Feature] 补齐写过滤器的 panic 全批 热注册与重发边界`。

### Task 4: 服务层透传(宿主从 `SseEventBusService` 注册)

**Files:**
- Modify: `crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sse_event_bus/service.rs`(`SseEventBusBackend` trait 约 :56-80;`SseEventBusService` impl 块 :155)
- Modify: `crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sse_event_bus/bus.rs`(`impl SseEventBusBackend for EventBus`,文件尾部)
- Test: `crates/core/plugins/interfaces-and-services/sdk-integration/tests/unit/plugin/sse_event_bus/bus.rs`

**Interfaces:**
- Consumes: Task 2 的 `WriteFilter`/`add_write_filter`。
- Produces: `SseEventBusService::add_write_filter(&self, filter: WriteFilter)`;`SseEventBusBackend` trait 新增**带默认空实现**的方法 `fn add_write_filter(&self, _filter: WriteFilter) {}`(测试替身不被迫实现)。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn service_and_backend_trait_expose_write_filter_registration() {
    let backend: Arc<dyn SseEventBusBackend> = Arc::new(EventBus::new(Default::default()).unwrap());
    backend.add_write_filter(Arc::new(|request| request.input.event_type != "noise.debug"));
    let service = SseEventBusService::new(backend);
    let receipt = service./* 发布入口,见下 */ ;
    assert!(matches!(receipt, Err(EventAppendError::Filtered)));
}
```

发布入口用 `SseEventBusService` 现有的发布方法(service.rs :355-377 一带,`self.backend.append_with_observer/append_publication` 的那个 pub 方法——以文件里的实际方法名为准,选能同步拿回执的那个)。测试文件已 `use super::super::service::SseEventBusBackend;`,补 `SseEventBusService` 的导入即可。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-sdk-integration --lib sse_event_bus`
Expected: FAIL,trait 上没有 `add_write_filter`。

- [ ] **Step 3: 实现**

1. `SseEventBusBackend` trait 加默认方法(带 doc:注册落盘前过滤器,默认忽略,真实实现在总线):
   ```rust
   fn add_write_filter(&self, _filter: crate::sse_event_bus::WriteFilter) {}
   ```
2. `impl SseEventBusBackend for EventBus`(bus.rs 尾部)覆写:调 `self.add_write_filter(filter)`。
3. `SseEventBusService` 加 pub 方法透传:`self.backend.add_write_filter(filter)`。

- [ ] **Step 4: 跑测试确认通过 + 门禁**

Run: `cargo test -p codeagent-plugin-sdk-integration --lib sse_event_bus && python -B scripts/check_test_layout.py`
Expected: PASS + 布局有效。

- [ ] **Step 5: 提交**

标题建议 `[Feature] 事件总线服务暴露写过滤器注册`。

### Task 5: agent-kernel 发布失败的显式映射

**Files:**
- Modify: `crates/core/plugins/execution-and-scheduling/agent-kernel/src/publish/mod.rs:36`(`pub enum PublicationFailure`)
- Modify: `crates/core/bootstrap-agent-kernel/src/events/agent_kernel_sink.rs:57`(`fn map_append_error`,现在 `Filtered` 落在 `_ => Unavailable` 通配里,语义错误)
- Test: 按测试布局规则在 `crates/core/bootstrap-agent-kernel/tests/unit/` 下给 `agent_kernel_sink` 建单测入口(源文件里 `#[cfg(test)] #[path = ...]` 声明,路径按仓库 `check_test_layout.py` 认可的组织方式)

**Interfaces:**
- Consumes: Task 1 的 `EventAppendError::Filtered`。
- Produces: `PublicationFailure::Filtered`(新变体,`Clone, Copy` 单元变体无负担);`map_append_error` 显式臂。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn filtered_append_error_maps_to_filtered_publication_failure() {
    assert_eq!(
        map_append_error(EventAppendError::Filtered),
        PublicationFailure::Filtered
    );
}
```

`map_append_error` 是私有函数,测试模块经 `#[cfg(test)] #[path]` 挂进源文件后用 `super::map_append_error` 访问(仓库已有同款先例)。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-bootstrap-agent-kernel --lib`(包名以该 crate `Cargo.toml` 的 `name` 为准)
Expected: FAIL,`PublicationFailure` 没有 `Filtered` 变体。

- [ ] **Step 3: 实现**

`PublicationFailure` 加 `/// 被写侧过滤器拦下,未落盘。 Filtered,`;`map_append_error` 加显式臂 `EventAppendError::Filtered => PublicationFailure::Filtered,`。若有别处对 `PublicationFailure` 做穷举匹配,编译器会指路,逐处补齐(语义:被滤=宿主策略,不是故障)。

- [ ] **Step 4: 跑测试确认通过**

Run: 同 Step 2 命令,Expected: PASS。

- [ ] **Step 5: 提交**

标题建议 `[Bug] 发布失败分类补写过滤器拦截项`。

### Task 6: 收尾验证

**Files:** 无新改动;验证与清理。

- [ ] **Step 1: 全量验证**

```sh
cargo test -p codeagent-plugin-sdk-integration
cargo check --workspace --all-targets --locked
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_test_layout.py
```

Expected: sdk-integration 测试除既有的 `sse_boundaries`(ecosystem-compatibility/agent-kernel 历史引用,独立清理线)外全绿;check 若出现 `apps/server` integration 的既有编译错误(`workspaces_trust_update`),与本计划无关,如实记录即可。

- [ ] **Step 2: 任务收尾清理审查**

按仓库规则审查本任务产生的持久化内容:无临时脚本/快照/输出则明确说明;勾掉本文件所有 checkbox。

---

## 过滤器怎么写(给注册方的大白话示例)

注册方(宿主装配期或后续要接的配置)拿到的 `&BatchAppend` 字段全解:

```text
BatchAppend
├─ workspace / publication_key / issued_at    (路由与去重元数据)
└─ input: EventAppendInput
   ├─ event_type: String                      (事件类型名,先拿它圈范围,最便宜)
   ├─ session_id / parent_session_id: Option<String>
   ├─ payload: serde_json::Value              (业务载荷,完整 JSON)
   └─ envelope: Option<PublicEventEnvelope>   (信封路径时是完整信封,含 visibility/source/meta)
```

"有没有某参数 + 参数类型 + 参数格式"三段式示例:

```rust
service.add_write_filter(Arc::new(|request: &BatchAppend| {
    if request.input.event_type != "agent-runtime/loop.tool_call_completed" {
        return true;                       // 不归我管,放行
    }
    let Some(tool) = request.input.payload.get("tool") else { return true }; // 无参数放行
    let Some(name) = tool.as_str() else { return true };                     // 类型不符放行
    !name.starts_with("internal-")         // 格式命中才拦
}));
```

记住三条:字段名是**领域形态**(snake_case);谓词跑在写线程上要快;返回 `true` 是放行、`false` 才是拦。
