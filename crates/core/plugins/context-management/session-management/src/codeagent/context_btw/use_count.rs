//! `/btw` 使用计数（`btwUseCount`）：命令预处理的计数递增。
//!
//! 设计依据：`function_spec/内核/Core-Context/会话/详细设计-内核-上下文-上下文管理.md`
//! AR-BTW-07（:1214）要求命令预处理递增 `btwUseCount`，参考实现的落点是 `saveGlobalConfig`
//! （`btw-logic.ts:149-152`），即用户级全局配置。本仓对应的全局配置通道是配置插件发布的
//! 用户层设置文件 `~/.cac.json`，因此本模块把计数写在其中的 `btwUseCount` 字段——与
//! `skillUsage` 等使用记录同处一本全局状态文件，同样只认用户级那一份。
//!
//! 契约的预处理接口是同步的（设计 3.1.6.6），而配置通道是异步的：这里**先做内存自增**作为
//! 调用侧结果，写入交给后台任务（fire-and-forget）；配置服务缺席时只保留内存计数并记 debug，
//! 不伪造写入、不落盘。读取与写入之间没有锁，并发 `/btw` 可能丢一次递增——参考实现的
//! `saveGlobalConfig` 同样是读改写，没有并发保证。

use std::sync::atomic::{AtomicU64, Ordering};

use configuration_and_feature_flags_contracts::services::{
    ScopedSettingsProvider, ScopedSettingsWriter, SettingsProvider, SettingsWriter,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, FieldSpec, Registration, SettingsEdit, SettingsError, SettingsMutation,
    SettingsValue, WritableSource,
};
use cordis_plugin_sdk::PluginRunContext;

/// 计数在用户级配置里的字段名（对应设计与源码的 `btwUseCount`）。
pub const USE_COUNT_KEY: &str = "btwUseCount";

/// 登记的配置所有者：写入 `btwUseCount` 时也以它为所有者。
pub const REGISTRANT: &str = "context-btw";

/// 写入时发现文件被其他程序改写，重新读取后再试的次数。
const MAX_RETRIES: usize = 3;

/// `btwUseCount` 的字段登记：用户级全局配置（`~/.cac.json`）里的整数。
///
/// 配置模块只返回登记过的字段，写入也按所有者校验，因此与 `skillUsage` 一样在插件挂载时登记。
pub fn use_count_registration() -> Registration {
    Registration::new(
        REGISTRANT,
        [FieldSpec::integer(USE_COUNT_KEY)
            .in_cac_json()
            .only_in([WritableSource::User])],
    )
}

/// 全局旁路提问使用计数（`btwUseCount`）。
#[derive(Debug, Default)]
pub struct BtwUseCount {
    /// 本进程内已记录次数：配置通道缺席时它是唯一可见结果，也是日志的取值来源。
    recorded: AtomicU64,
}

impl BtwUseCount {
    /// 空计数。
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一次 `/btw` 预处理：内存计数 +1，并把累计值交给后台任务写入用户级配置。
    ///
    /// 配置值与本函数返回值相互独立：返回值只是本进程自开始以来记录到的次数，权威计数在
    /// `~/.cac.json` 的 `btwUseCount` 字段里（后台任务按「读—加一—写」推进它）。
    /// # 参数
    /// - `run`：当前插件代次，用于解析可选的配置服务。
    /// # 返回值
    /// 本进程内记录后的次数（从 1 开始）。
    pub fn record(&self, run: &PluginRunContext) -> u64 {
        let recorded = self.recorded.fetch_add(1, Ordering::Relaxed) + 1;
        let Ok(writer) = run.service_snapshot::<SettingsWriter>() else {
            agent_telemetry::event!(Debug, "btw_use_count_not_persisted");
            tracing::debug!(
                target: super::LOG_TARGET,
                count = recorded,
                reason = "settings_service_absent",
                "btw_use_count_not_persisted"
            );
            return recorded;
        };
        let provider = run
            .service_snapshot::<SettingsProvider>()
            .ok()
            .map(|provider| provider.for_owner(REGISTRANT));
        let writer = writer.for_owner(REGISTRANT);
        // 预处理是同步接口（3.1.6.6），持久化不能在调用线程上等配置通道。
        tokio::spawn(async move {
            if persist(provider.as_ref(), &writer).await.is_err() {
                agent_telemetry::event!(Warn, "btw_use_count_not_persisted");
                tracing::warn!(
                    target: super::LOG_TARGET,
                    { "error.type" = "settings_write" },
                    "btw_use_count_not_persisted"
                );
            }
        });
        recorded
    }

    /// 本进程已记录的次数（测试接缝）。
    pub fn recorded(&self) -> u64 {
        self.recorded.load(Ordering::Relaxed)
    }
}

/// 把配置里的 `btwUseCount` 加一写回；文件在读取之后被改动时重读再试。
///
/// 没有配置读取端口就无法拿到写入所需的层哈希：此时保留内存计数（调用方已记 debug），
/// 不在缺失哈希的情况下强行写配置。
async fn persist(
    provider: Option<&ScopedSettingsProvider>,
    writer: &ScopedSettingsWriter,
) -> Result<(), SettingsError> {
    let Some(provider) = provider else {
        return Err(SettingsError::Unavailable(
            "settings provider is absent, so btwUseCount was not written".to_owned(),
        ));
    };
    for attempt in 0..=MAX_RETRIES {
        let layer = provider.read_user().await?;
        let Some(hash) = layer.hash else {
            return Err(SettingsError::Unavailable(
                "the user settings layer is unreadable, so btwUseCount was not written".to_owned(),
            ));
        };
        let next = count_of(&layer) + 1_u64;
        let edit = SettingsEdit::Set {
            path: USE_COUNT_KEY.to_owned(),
            value: SettingsValue::from(next),
        };
        match writer
            .write_user(SettingsMutation::Edits(vec![edit]), Some(hash))
            .await
        {
            Ok(_) => return Ok(()),
            Err(SettingsError::LayerHashConflict { .. }) if attempt < MAX_RETRIES => continue,
            Err(error) => return Err(error),
        }
    }
    Err(SettingsError::Unavailable(
        "btwUseCount could not be written: the settings layer kept changing".to_owned(),
    ))
}

/// 从用户层配置读出当前计数；缺失或不是整数时按 0 处理。
fn count_of(layer: &ConfigLayer) -> u64 {
    layer
        .values
        .as_ref()
        .and_then(|values| values.get(USE_COUNT_KEY))
        .and_then(SettingsValue::as_number)
        .and_then(|number| number.as_str().parse::<u64>().ok())
        .unwrap_or(0_u64)
}
