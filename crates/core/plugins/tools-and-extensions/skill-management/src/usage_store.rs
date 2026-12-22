//! 技能使用记录的存储：经配置插件保存在 `~/.cac.json` 的 `skillUsage` 字段里。
//!
//! 记录使用的调用来自同步代码（斜杠命令的展开、Skill 工具的加载），而配置插件的
//! 接口是异步的。这里把调用放进队列，由后台任务取出后再读写配置文件；读取使用
//! 最近一份缓存的记录。`~/.cac.json` 被其他程序改写时，技能管理插件收到变更通知
//! 后让缓存重新加载。

use codeagent_extension_assets::usage::{self, Recorded, UsageStat, UsageStore};
use configuration_and_feature_flags_contracts::services::{
    ScopedSettingsProvider, ScopedSettingsWriter,
};
use configuration_and_feature_flags_contracts::settings::{
    LayerHash, SettingsEdit, SettingsError, SettingsMutation, SettingsValue,
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io,
    path::PathBuf,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use tokio::sync::mpsc;

/// 使用记录在全局状态文件里的字段名。
const USAGE_KEY: &str = "skillUsage";
/// 提交时发现文件被改动，重新读取后再试的次数。
const MAX_RETRIES: usize = 5;

/// 后台任务处理的请求。
#[derive(Debug)]
enum Request {
    /// 记下一次使用。
    Record(String),
    /// 全局状态文件被其他程序改写，重新读取使用记录。
    Refresh,
}

/// 最近一次读取或写入得到的状态。
#[derive(Clone, Default)]
struct Current {
    /// 已知的使用记录。
    stats: Arc<BTreeMap<String, UsageStat>>,
    /// 用户层的设置文件的哈希，提交时带上它。文件读不出来（例如不是合法的
    /// JSON）时为空，此时不写入，与早期版本一样不覆盖有问题的文件。
    hash: Option<LayerHash>,
    /// 全局状态文件里是否已有 `skillUsage` 字段。
    present: bool,
}

/// 经配置插件保存的使用记录。
pub(crate) struct ConfigUsageStore {
    provider: ScopedSettingsProvider,
    writer: ScopedSettingsWriter,
    current: RwLock<Current>,
    /// 早期版本的使用记录文件，迁入配置后删除。
    legacy_file: PathBuf,
    requests: mpsc::UnboundedSender<Request>,
    /// 后台任务取走请求的接收端，只允许一个任务处理请求。
    receiver: Mutex<Option<mpsc::UnboundedReceiver<Request>>>,
}

impl ConfigUsageStore {
    /// 用配置插件发布的读写服务创建。`legacy_file` 是早期版本的使用记录文件，
    /// 启动时把其中的记录迁入配置。创建后调用 [`Self::run`] 在后台处理请求。
    pub(crate) fn new(
        provider: ScopedSettingsProvider,
        writer: ScopedSettingsWriter,
        legacy_file: PathBuf,
    ) -> Arc<Self> {
        let (requests, receiver) = mpsc::unbounded_channel();
        Arc::new(Self {
            provider,
            writer,
            current: RwLock::new(Current::default()),
            legacy_file,
            requests,
            receiver: Mutex::new(Some(receiver)),
        })
    }

    /// 读取已有的记录并迁入旧文件，然后处理记录使用的请求，直到存储被释放。
    /// 调用方把返回的未来交给插件的后台任务。
    pub(crate) async fn run(self: Arc<Self>) {
        let receiver = self
            .receiver
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let Some(mut receiver) = receiver else {
            return;
        };
        self.initialize().await;
        while let Some(request) = receiver.recv().await {
            let result = match request {
                Request::Record(name) => self.save(&name).await.map(|_| ()),
                Request::Refresh => self.reload().await,
            };
            if let Err(error) = result {
                agent_telemetry::event!(Warn, "skill usage could not be recorded");
                tracing::warn!({ "error.type" = ?error.kind() }, "skill usage could not be recorded");
            }
        }
    }

    /// 读取已有的记录，再把旧文件里的记录迁入配置。重复调用没有副作用。
    /// 失败只记录日志：已有的记录仍然可以继续累加，旧文件留到下次启动再迁。
    pub(crate) async fn initialize(&self) {
        if let Err(error) = self.reload().await {
            agent_telemetry::event!(Warn, "skill usage could not be read");
            tracing::warn!({ "error.type" = ?error.kind() }, "skill usage could not be read");
        }
        if let Err(error) = self.move_earlier_records().await {
            agent_telemetry::event!(Warn, "earlier skill usage records could not be moved");
            tracing::warn!({ "error.type" = ?error.kind() }, "earlier skill usage records could not be moved");
        }
    }

    /// 让后台任务重新读取使用记录。
    pub(crate) fn refresh(&self) {
        let _ = self.requests.send(Request::Refresh);
    }

    /// 从配置插件读出使用记录，替换缓存。
    async fn reload(&self) -> io::Result<()> {
        let layer = self
            .provider
            .read_user()
            .await
            .map_err(|error| io::Error::other(error.to_string()))?;
        let (stats, present) = match &layer.values {
            Some(values) => match values.get(USAGE_KEY) {
                Some(value) => (parse_stats(value), true),
                None => (BTreeMap::new(), false),
            },
            None => (BTreeMap::new(), false),
        };
        *self
            .current
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Current {
            stats: Arc::new(stats),
            hash: layer.hash,
            present,
        };
        Ok(())
    }

    /// 早期版本的使用记录在单独的文件里。全局状态文件里还没有使用记录时，把旧记录
    /// 写入配置，成功后删除旧文件。
    async fn move_earlier_records(&self) -> io::Result<()> {
        let current = self.current();
        if current.present {
            return Ok(());
        }
        let merged = usage::legacy_usage(&self.legacy_file)?;
        if merged.is_empty() {
            return Ok(());
        }
        let records: serde_json::Map<String, Value> = merged
            .iter()
            .map(|(name, stat)| {
                (
                    name.clone(),
                    serde_json::to_value(stat).unwrap_or(Value::Null),
                )
            })
            .collect();
        let Some(hash) = current.hash else {
            return Err(io::Error::other(
                "the global store cannot be read, so earlier skill usage records were kept",
            ));
        };
        self.writer
            .write_user(
                SettingsMutation::Edits(vec![SettingsEdit::Set {
                    path: USAGE_KEY.to_owned(),
                    value: SettingsValue::from(Value::Object(records)),
                }]),
                Some(hash),
            )
            .await
            .map_err(|error| io::Error::other(error.to_string()))?;
        self.reload().await?;
        // 旧记录已经写入新的位置，旧文件不再需要。删除失败不影响使用。
        let _ = std::fs::remove_file(&self.legacy_file);
        Ok(())
    }

    /// 保存一次使用。文件在读取之后被改动时重新读取再试；同一个名称处于防抖
    /// 时间内时不记录。
    async fn save(&self, name: &str) -> io::Result<Recorded> {
        let now = usage::unix_now();
        for attempt in 0..=MAX_RETRIES {
            let current = self.current();
            let Some(hash) = current.hash else {
                return Err(io::Error::other(
                    "the global store cannot be read, so skill usage was not recorded",
                ));
            };
            if is_debounced(&current.stats, name, now) {
                return Ok(Recorded::Ignored);
            }
            let stat = UsageStat {
                usage_count: current
                    .stats
                    .get(name)
                    .map_or(1, |known| known.usage_count + 1),
                timestamp: Some(now),
            };
            let edit = SettingsEdit::SetPath {
                segments: vec![USAGE_KEY.to_owned(), name.to_owned()],
                value: SettingsValue::from(serde_json::to_value(stat).unwrap_or(Value::Null)),
            };
            match self
                .writer
                .write_user(SettingsMutation::Edits(vec![edit]), Some(hash))
                .await
            {
                Ok(result) => {
                    self.replace(name, stat, Some(result.hash));
                    return Ok(Recorded::Counted);
                }
                // 另一处改动先一步提交，或者外部修改还在等待配置插件接纳。
                Err(SettingsError::LayerHashConflict { .. } | SettingsError::SourceBusy(_))
                    if attempt < MAX_RETRIES =>
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    self.reload().await?;
                }
                Err(error) => return Err(io::Error::other(error.to_string())),
            }
        }
        Err(io::Error::other(
            "the global store kept changing; skill usage was not recorded",
        ))
    }

    /// 最近一次读取或写入得到的状态。
    fn current(&self) -> Current {
        self.current
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 把一次保存的结果并入缓存，并记下新的哈希。
    fn replace(&self, name: &str, stat: UsageStat, hash: Option<LayerHash>) {
        let mut current = self
            .current
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut stats = current.stats.as_ref().clone();
        stats.insert(name.to_owned(), stat);
        current.stats = Arc::new(stats);
        current.hash = hash;
        current.present = true;
    }
}

impl UsageStore for ConfigUsageStore {
    fn record(&self, name: &str) -> io::Result<Recorded> {
        // 防抖按缓存判断；写入由后台任务完成，它保存时会再判断一次。
        if is_debounced(&self.current().stats, name, usage::unix_now()) {
            return Ok(Recorded::Ignored);
        }
        self.requests
            .send(Request::Record(name.to_owned()))
            .map_err(|_| io::Error::other("the skill usage store is no longer running"))?;
        // 请求已受理；保存失败时后台任务记录日志。
        Ok(Recorded::Counted)
    }

    fn stats(&self) -> Arc<BTreeMap<String, UsageStat>> {
        self.current().stats
    }
}

/// 同一个名称距离上一次被记录的使用不足防抖时间。
fn is_debounced(stats: &BTreeMap<String, UsageStat>, name: &str, now: u64) -> bool {
    stats
        .get(name)
        .and_then(|stat| stat.timestamp)
        .is_some_and(|last| now.saturating_sub(last) < usage::DEBOUNCE.as_secs())
}

/// 解析 `skillUsage` 字段。它不是对象时得到空的统计；单条记录不合法时跳过它，
/// 不影响其他记录。
fn parse_stats(value: &SettingsValue) -> BTreeMap<String, UsageStat> {
    let Ok(Value::Object(records)) = serde_json::to_value(value) else {
        return BTreeMap::new();
    };
    records
        .into_iter()
        .filter_map(|(name, record)| serde_json::from_value(record).ok().map(|stat| (name, stat)))
        .collect()
}

/// 早期版本的使用记录文件：用户主目录下的 `.cac/skill-usage.jsonl`。它与配置插件
/// 定位全局状态文件的方式一致，都取系统主目录。
#[must_use]
pub(crate) fn default_legacy_file() -> PathBuf {
    std::env::home_dir()
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| PathBuf::from("."))
        .join(usage::LEGACY_USAGE_FILE)
}

#[cfg(test)]
#[path = "../tests/unit/usage_store/tests.rs"]
mod tests;
