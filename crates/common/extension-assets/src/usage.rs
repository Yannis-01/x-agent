//! 技能使用记录：记录每个技能和命令的使用次数和最近使用时间，并由它们算出
//! 哪些常驻在模型的上下文里。
//!
//! 记录保存在用户配置目录下的 `skill-usage.jsonl`（默认是 `~/.cac`），每行一个
//! 技能或命令，只有三个字段：
//!
//! ```json
//! {"skillName":"deploy","usageCount":3,"timestamp":1796628804}
//! ```
//!
//! 每使用一次，`usageCount` 加一，`timestamp` 更新为这次使用的时间（Unix 秒数）。
//! 同一个技能或命令在 [`DEBOUNCE`] 内再次使用不记录：连续调用（例如重试）不会
//! 把使用次数刷高。
//!
//! 常驻评分：技能搜索开启时，只有得分最高的 [`RESIDENT_LIMIT`] 项注入上下文，
//! 其余的由模型通过 `skill_search` 工具查找。得分由使用次数和最近一次使用的
//! 时间算出，见 [`UsageStat::resident_score`]。

use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use serde::{Deserialize, Serialize};

/// 记录文件的名称，位于用户配置目录（`~/.cac`）下。
pub const USAGE_FILE: &str = "skill-usage.jsonl";

/// 环境变量：覆盖用户配置目录。
pub const CONFIG_DIR_VARIABLE: &str = "CODEAGENT3_CONFIG_DIR";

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

/// 读和写之间只允许一个调用方，避免两个会话同时加一时互相覆盖。
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 一个技能或命令的使用情况。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct UsageStat {
    /// 被记录下来的使用次数。
    pub usage_count: u64,
    /// 最近一次被记录的使用时间（Unix 秒数）；从未使用时为 `None`。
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
            None => 0.0,
        };
        frequency + recency
    }
}

/// 文件中的一行。
#[derive(Debug, Deserialize, Serialize)]
struct StoredUsage {
    #[serde(rename = "skillName")]
    name: String,
    /// 旧格式的记录每行代表一次使用，没有这个字段，按一次计。
    #[serde(rename = "usageCount", default = "one_use")]
    usage_count: u64,
    #[serde(default)]
    timestamp: Option<u64>,
}

fn one_use() -> u64 {
    1
}

/// 一次使用有没有被记下。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Recorded {
    /// 使用次数加了一。
    Counted,
    /// 处于防抖时间内，没有记录。
    Ignored,
}

/// 记下一次技能或命令的使用。失败只记录日志：记录用途统计，不能让它影响
/// 调用。
pub fn record_usage(name: &str) {
    if let Err(error) = record_usage_in(&config_dir(), name, unix_now()) {
        tracing::warn!(error = %error, "skill usage could not be recorded");
    }
}

/// 在 `directory` 中记下一次发生在 `now` 的使用。目录和时刻由调用方给出，
/// 便于检验防抖。
fn record_usage_in(directory: &Path, name: &str, now: u64) -> io::Result<Recorded> {
    let _guard = WRITE_LOCK
        .lock()
        .map_err(|_| io::Error::other("skill usage lock is poisoned"))?;
    let mut stats = read_usage_stats(directory)?;
    let stat = stats.entry(name.to_owned()).or_default();
    // 防抖：距离上一次被记录的使用不足 DEBOUNCE 时不记录，时间也不顺延。
    if let Some(last) = stat.timestamp
        && now.saturating_sub(last) < DEBOUNCE.as_secs()
    {
        return Ok(Recorded::Ignored);
    }
    stat.usage_count += 1;
    stat.timestamp = Some(now);
    write_usage_stats(directory, &stats)?;
    Ok(Recorded::Counted)
}

/// 读出每个技能或命令的使用情况。文件不存在时返回空的统计；无法解析的行
/// 跳过。
pub fn read_usage_stats(directory: &Path) -> io::Result<BTreeMap<String, UsageStat>> {
    let path = directory.join(USAGE_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(BTreeMap::new());
    };
    let mut stats: BTreeMap<String, UsageStat> = BTreeMap::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let Ok(stored) = serde_json::from_str::<StoredUsage>(line) else {
            continue;
        };
        let stat = stats.entry(stored.name).or_default();
        stat.usage_count += stored.usage_count;
        stat.timestamp = stat.timestamp.max(stored.timestamp);
    }
    Ok(stats)
}

/// 整份重写。先写临时文件再改名，改名在同一卷上是原子的，中断时磁盘上留下
/// 的仍是上一次写好的内容。
fn write_usage_stats(directory: &Path, stats: &BTreeMap<String, UsageStat>) -> io::Result<()> {
    std::fs::create_dir_all(directory)?;
    let path = directory.join(USAGE_FILE);
    let mut text = String::new();
    for (name, stat) in stats {
        let line = serde_json::to_string(&StoredUsage {
            name: name.clone(),
            usage_count: stat.usage_count,
            timestamp: stat.timestamp,
        })?;
        text.push_str(&line);
        text.push('\n');
    }
    let temporary = path.with_extension("jsonl.tmp");
    std::fs::write(&temporary, text)?;
    std::fs::rename(&temporary, &path)
}

/// 用户配置目录：环境变量 [`CONFIG_DIR_VARIABLE`]，否则是用户主目录下的 `.cac`。
pub fn config_dir() -> PathBuf {
    if let Some(directory) = std::env::var_os(CONFIG_DIR_VARIABLE).map(PathBuf::from) {
        return directory;
    }
    home_dir().join(".cac")
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 当前时间的 Unix 时间戳（秒）。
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
            let score = stats.get(name).map_or(0.0, |stat| stat.resident_score(now));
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
