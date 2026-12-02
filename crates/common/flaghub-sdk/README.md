# FlagHub SDK for Rust

按 CodeAgentDesign 的《详细设计-内核-基础设施-附-特性开关SDK》实现，文档源版本为 CodeAgentDesign 的 0c1b30c。crate 名称为 codeagent-flaghub-sdk。

SDK 从 FlagHub 读取配置，在进程内同步执行规则求值。规则支持强制、灰度放量、实验、14 种条件和保存组。缓存沿用 ~/.cac/feature-flag-cache.json 格式，通过同目录临时文件原子替换。每个进程持有各自的内存快照。

## 使用

SDK 通过 SdkInitOptions 接收服务地址、项目密钥和账号令牌。部署环境变量及企业登录由宿主处理。

```rust
use codeagent_flaghub_sdk::{SdkInitOptions, get_feature_flag_sdk};

async fn check_preview(base_url: String, sdk_key: String) -> Result<bool, codeagent_flaghub_sdk::InitError> {
    let sdk = get_feature_flag_sdk();
    sdk.init(SdkInitOptions {
        base_url,
        sdk_key: Some(sdk_key),
        ..Default::default()
    }).await?;
    sdk.check_and_refresh().await;
    let preview = sdk.get_feature_value("preview", false);
    sdk.destroy();
    Ok(preview)
}
```

初始化同步预热缓存。默认由调用方主动刷新。启用 enable_auto_refresh 时，SDK 在后台发起首次拉取，随后按默认五分钟加固定抖动的间隔轮询。版本相同时跳过全量拉取，空特性表保留上次快照。销毁会停止后台任务，保留快照、覆写和订阅。换账号后重新初始化会读取共享缓存，并在下一次刷新时拉取全量。

FeatureFlagSDK 提供布尔、类型化值和完整归因三种求值入口。缓存命中后的订阅会异步补发，调用返回的函数即可取消订阅。FeatureCache、FeatureFlagApiClient、ConfigRefresher 以及独立求值函数也可直接使用。

## 由宿主管理生命周期

Cordis 等宿主可通过 Client 持有快照，自行调度 refresh 并在代次退出时取消任务。Client 接收请求级属性和当前账号令牌。宿主保留更高优先级的会话、进程及 Profile 覆写。

## 与详细设计对照

源码模块与 §2.1 一一对应：sdk.rs、cache.rs、refresher.rs、evaluator.rs（定向在 evaluator/targeting.rs）、api.rs、hash_bucket.rs、attribute_store.rs、attribute_registry.rs、error.rs；model.rs 承载 §3 的 payload 类型。§10.7 的日志文案逐条对齐，统一使用 tracing target codeagent_feature_flags。

内部锁在中毒后恢复内部状态继续使用，不在库代码里 panic；远端配置响应体默认上限为 MAX_RESPONSE_BYTES（16 MiB），可经 FeatureFlagApiClientOptions.max_response_bytes 调整：先按 Content-Length 预检，再按块读取并在超限时立即停止，超限按不可用处理。

以下是与文档字面不同、经确认保留的实现决定：

- 实验变体全为零权重时按 §4.3 流程图和系统规格功能特性 4 跳过该规则，回退默认值。§4.8 表中"全零权重兜底最后一个变体"一行与流程图矛盾，以流程图为准。存在正权重但累计边界未命中时返回最后一个变体。
- get_attribute_key 对未注册名称 panic，遵循 §9.5 与系统规格"全链路唯一报错点"。插件篇 §1.2.7 写的"返回空字符串"会让拼写错误静默通过，未采用。
- ConfigPayload 的映射使用 BTreeMap 而非 HashMap，保证缓存文件与 reload 比较的确定性。
- ConfigRefresher::start 在没有 Tokio 运行时时返回 Err(NoRuntime)，签名比 §8.7 多一层 Result。
- EvalResult.value 是 String；未命中键以空串加 EvalSource::NotFound 表示，decoded_value 返回 None。
- FeatureCache::load_disk 在缓存文件缺失或损坏时保留当前内存快照，不用空配置覆盖已加载的配置。
- 临时文件名为 feature-flag-cache.json.{pid}.{random}.tmp，在 §7.7 的 PID 后缀之外附加随机段，避免同进程并发写互相覆盖。

## 验证

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

九个集成测试文件覆盖缓存、HTTP 契约、评估、保存组、分桶、轮询和 SDK 生命周期。网络用例使用本机回环后端。

## 端到端验证 CodeAgent

`tools/flaghub-server` 是一个独立的 crate，提供一个常驻内存的 FlagHub 后台：实现本 SDK 读取的两个端点，并带管理接口用于改配置、注入故障（不可用、401、挂起、空配置、超限）和查看客户端实际发来的请求。`tests/codeagent_e2e.rs` 用它驱动真实的 `codeagent-server` 二进制，验证启动拉取与落盘、重启后的版本比较、非阻塞初始化、fail-open 与缓存保留、凭据解析链和 Profile 覆写热更新。用法与场景见 [tools/flaghub-server/README.md](tools/flaghub-server/README.md)。
