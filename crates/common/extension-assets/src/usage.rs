//! 技能使用记录：记录每个技能和命令的使用次数和最近使用时间，并由它们算出
//! 哪些常驻在模型的上下文中。
//!
//! 记录保存在用户主目录下全局状态文件 `~/.cac.json` 的 `skillUsage` 字段中，
//! 读写都经过配置插件：
//!
//! ```json
//! {
//!   "numStartups": 12,
//!   "skillUsage": {
//!     "deploy": { "usageCount": 3, "lastUseAt": 1796628804 }
//!   }
//! }
//! ```
//!
//! 这个文件里还有其他功能的字段，它们由各自的功能维护。
//!
//! 这个 crate 不依赖异步运行时，而配置插件的接口是异步的。所以这里只定义同步的
//! 存储接口 [`UsageStore`]：技能管理插件启动时提供一个经配置插件读写的实现，用
//! [`install_store`] 装入；没有装入实现时不记录使用。
//!
//! 每使用一次，`usageCount` 加一，`lastUseAt` 更新为这次使用的时间（Unix
//! 秒数）。同一个技能或命令在 [`DEBOUNCE`] 内再次使用不记录：连续调用（例如
//! 重试）不会把使用次数刷高。
//!
//! 早期版本把记录放在单独的文件 `~/.cac/skill-usage.jsonl` 中。提供存储的一方
//! 用 [`legacy_usage`] 读出旧记录，迁入配置后删除旧文件。
//!
//! 常驻评分：技能搜索开启时，只有得分最高的 [`RESIDENT_LIMIT`] 项注入上下文，
//! 其余的由模型通过 `skill_search` 工具查找。得分由使用次数和最近一次使用的
//! 时间算出，见 [`UsageStat::resident_score`]。

use std::{
    collections::BTreeMap,
    io,
    path::Path,
    sync::{Arc, RwLock},
    time::Duration,
};

use serde::{Deserialize, Serialize};

/// 早期版本存放使用记录的文件，位于用户配置目录下。
pub const LEGACY_USAGE_FILE: &str = ".cac/skill-usage.jsonl";

/// 防抖的时间：同一个技能或命令在这段时间内的多次使用只记一次。
pub const DEBOUNCE: Duration = Duration::from_secs(60);

/// 常驻上下文的技能和命令的数量上限。
pub const RESIDENT_LIMIT: usize = 30;

/// 常驻评分中“使用次数”一项的权重。
pub const WEIGHT_FREQUENCY: f64 = 0.6;

/// 常驻评分中“最近使用”一项的权重。
pub const WEIGHT_RECENCY: f64 = 0.4;

/// 最近使用的影响减半所需要的天数。
pub const HALF_LIFE_DAYS: f64 = 7.0;

const SECONDS_PER_DAY: f64 = 86_400.0;

/// 一个技能或命令的使用情况。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
pub struct UsageStat {
    /// 被记录下来的使用次数。
    #[serde(rename = "usageCount", default)]
    pub usage_count: u64,
    /// 最近一次被记录的使用时间（Unix 秒数）；从未使用时为 `None`。
    ///
    /// 文件中的字段名是 `lastUseAt`。早期版本写成 `timestamp`，读取时也认这个
    /// 名字，写入时一律用 `lastUseAt`。
    #[serde(rename = "lastUseAt", alias = "timestamp", default)]
    pub timestamp: Option<u64>,
}

impl UsageStat {
    /// 常驻评分：
    ///
    /// ```text
    /// score = WEIGHT_FREQUENCY × log2(usageCount + 1)
    ///       + WEIGHT_RECENCY × 0.5^(daysSinceUse / HALF_LIFE)
    /// ```
    ///
    /// 使用得越多、最近越常用，得分越高。每过 [`HALF_LIFE_DAYS`] 天，“最近使用”
    /// 一项减半；从未使用的得分为 0。
    pub fn resident_score(&self, now: u64) -> f64 {
        let frequency = WEIGHT_FREQUENCY * ((self.usage_count as f64 + 1.0).log2());
        let recency = match self.timestamp {
            Some(last) if now >= last => {
                let days = (now - last) as f64 / SECONDS_PER_DAY;
                WEIGHT_RECENCY * 0.5f64.powf(days / HALF_LIFE_DAYS)
            }
            // 时钟回拨时当作刚刚使用。
            Some(_) => WEIGHT_RECENCY,
            None => 0.0_f64,
        };
        frequency + recency
    }
}

/// 一次使用有没有被记下。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Recorded {
    /// 使用次数加了一。
    Counted,
    /// 处于防抖时间内，没有记录。
    Ignored,
}

/// 技能使用记录的存储。记录使用的调用方在同步代码里，不能等待异步操作，所以
/// 接口是同步的；持久化由实现在后台完成。
pub trait UsageStore: Send + Sync {
    /// 记下一次使用，返回它有没有被记下。持久化失败时返回错误。
    fn record(&self, name: &str) -> io::Result<Recorded>;
    /// 当前已知的全部使用记录。
    fn stats(&self) -> Arc<BTreeMap<String, UsageStat>>;
}

static STORE: RwLock<Option<Arc<dyn UsageStore>>> = RwLock::new(None);

/// 装入记录使用的存储，替换之前装入的那一个。
pub fn install_store(store: Arc<dyn UsageStore>) {
    *STORE
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(store);
}

/// 撤下之前装入的 `store`，之后不再记录使用。装入的是别的存储时不做任何事，
/// 这样提供存储的插件重新激活时，新一代装入的存储不会被旧一代的清理撤掉。
pub fn remove_store(store: Arc<dyn UsageStore>) {
    let mut installed = STORE
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if installed
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, &store))
    {
        *installed = None;
    }
}

fn store() -> Option<Arc<dyn UsageStore>> {
    STORE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 记下一次技能或命令的使用。没有装入存储时不记录；持久化失败只记录日志，
/// 因为记录只用途统计，不能让它影响调用。
pub fn record_usage(name: &str) {
    let Some(store) = store() else {
        tracing::debug!("skill usage is not recorded because no store is installed");
        return;
    };
    if let Err(error) = store.record(name) {
        tracing::warn!(error = %error, "skill usage could not be recorded");
    }
}

/// 读出每个技能或命令的使用情况。没有装入存储，或者记录还读不出来时，得到
/// 空的统计。
#[must_use]
pub fn usage_stats() -> BTreeMap<String, UsageStat> {
    store()
        .map(|store| store.stats().as_ref().clone())
        .unwrap_or_default()
}

/// 早期版本的记录文件：每行一个 JSON 对象，至少有 `skillName` 和 `timestamp`，
/// 新一点的行还带有 `usageCount`（没有时按一次计）。
///
/// # Errors
///
/// 文件存在却读不出来时返回错误；文件不存在时得到空的统计。
pub fn legacy_usage(path: &Path) -> io::Result<BTreeMap<String, UsageStat>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error),
    };
    #[derive(Deserialize)]
    struct Legacy {
        #[serde(rename = "skillName")]
        name: String,
        #[serde(rename = "usageCount", default = "one_use")]
        usage_count: u64,
        #[serde(default)]
        timestamp: Option<u64>,
    }
    let mut stats: BTreeMap<String, UsageStat> = BTreeMap::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let Ok(record) = serde_json::from_str::<Legacy>(line) else {
            continue;
        };
        let stat = stats.entry(record.name).or_default();
        stat.usage_count += record.usage_count;
        stat.timestamp = stat.timestamp.max(record.timestamp);
    }
    Ok(stats)
}

fn one_use() -> u64 {
    1
}

/// 当前时间的 Unix 时间戳（秒）。
#[must_use]
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// 常驻上下文的技能和命令：`forced` 中同时也在 `candidates` 里的名称始终
/// 常驻，再加上 `candidates` 中得分最高的至多 `limit` 项。
///
/// 没有使用记录的候选项得分为 0，也参与排序。所以候选不超过 `limit` 项时它们
/// 全部常驻。得分相同时按名称排序，结果不随读取顺序变化。配置为始终常驻、
/// 但已经不存在的名称不产生任何效果。
#[must_use]
pub fn resident_names(
    candidates: &[String],
    stats: &BTreeMap<String, UsageStat>,
    forced: &[String],
    now: u64,
    limit: usize,
) -> std::collections::BTreeSet<String> {
    let mut resident: std::collections::BTreeSet<String> = forced
        .iter()
        .filter(|name| candidates.contains(name))
        .cloned()
        .collect();
    let mut ranked: Vec<(f64, &String)> = candidates
        .iter()
        .map(|name| {
            let score = stats
                .get(name)
                .map_or(0.0_f64, |stat| stat.resident_score(now));
            (score, name)
        })
        .collect();
    ranked.sort_by(|left, right| right.0.total_cmp(&left.0).then_with(|| left.1.cmp(right.1)));
    resident.extend(ranked.into_iter().take(limit).map(|(_, name)| name.clone()));
    resident
}

#[cfg(test)]
#[path = "../tests/unit/usage/tests.rs"]
mod tests;
