//! 技能使用记录：记录每个技能和命令的使用次数和最近使用时间，并由它们算出
//! 哪些常驻在模型的上下文里。
//!
//! 记录保存在用户主目录下全局状态文件 `~/.cac.json` 的 `skillUsage` 字段中，
//! 每个技能或命令一项：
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
//! 这个文件里还有其他功能的字段（启动次数、引导状态等），它们由各自的功能
//! 写入。写入使用记录时，文件里原有的其他内容原样保留。
//!
//! 每使用一次，`usageCount` 加一，`lastUseAt` 更新为这次使用的时间（Unix
//! 秒数）。同一个技能或命令在 [`DEBOUNCE`] 内再次使用不记录：连续调用（例如
//! 重试）不会把使用次数刷高。
//!
//! 早期版本把记录放在单独的文件 `~/.cac/skill-usage.jsonl` 中。它仍然能读取，
//! 并在下一次写入使用记录时迁入 `~/.cac.json`，旧文件随即删除。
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
use serde_json::{Value, json};

/// 全局状态文件的名称，位于用户主目录下。
pub const STATE_FILE: &str = ".cac.json";

/// 使用记录在全局状态文件中的字段名。
pub const USAGE_KEY: &str = "skillUsage";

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

/// 读和写之间只允许一个调用方，避免两个会话同时加一时互相覆盖。
static WRITE_LOCK: Mutex<()> = Mutex::new(());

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

/// 全局状态文件的路径：用户主目录下的 `.cac.json`。
pub fn state_file() -> PathBuf {
    home_dir().join(STATE_FILE)
}

/// 记下一次技能或命令的使用。失败只记录日志：记录用途统计，不能让它影响
/// 调用。
pub fn record_usage(name: &str) {
    if let Err(error) = record_usage_in(&state_file(), name, unix_now()) {
        tracing::warn!(error = %error, "skill usage could not be recorded");
    }
}

/// 在 `file`（全局状态文件）中记下一次发生在 `now` 的使用。文件和时刻由调用方
/// 给出，便于测试。
fn record_usage_in(file: &Path, name: &str, now: u64) -> io::Result<Recorded> {
    let _guard = WRITE_LOCK
        .lock()
        .map_err(|_| io::Error::other("skill usage lock is poisoned"))?;
    let mut document = Document::load(file)?;
    let stat = document.usage.entry(name.to_owned()).or_default();
    // 防抖：距离上一次被记录的使用不足 DEBOUNCE 时不记录，时间也不顺延。
    if let Some(last) = stat.timestamp
        && now.saturating_sub(last) < DEBOUNCE.as_secs()
    {
        return Ok(Recorded::Ignored);
    }
    stat.usage_count += 1;
    stat.timestamp = Some(now);
    document.write(file)?;
    Ok(Recorded::Counted)
}

/// 读出每个技能或命令的使用情况。文件不存在或没有使用记录时返回空的统计。
/// 文件不是合法的 JSON 时返回错误，调用方按“从未使用”处理。
pub fn read_usage_stats(file: &Path) -> io::Result<BTreeMap<String, UsageStat>> {
    Ok(Document::load(file)?.usage)
}

/// 全局状态文件在内存中的样子：其他功能的字段原样保留，使用记录单独取出。
struct Document {
    /// 文件的全部内容。写入时只替换其中的 `skillUsage`。
    raw: Value,
    usage: BTreeMap<String, UsageStat>,
    /// 旧文件中的记录已经并入 `usage`，写入后要删除旧文件。
    legacy_file: Option<PathBuf>,
}

impl Document {
    fn load(file: &Path) -> io::Result<Self> {
        let raw = match std::fs::read(file) {
            Ok(bytes) if bytes.iter().all(|byte| byte.is_ascii_whitespace()) => {
                Value::Object(Default::default())
            }
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                io::Error::other(format!("{} is not valid JSON: {error}", file.display()))
            })?,
            // 文件还不存在：从空文件开始。
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Value::Object(Default::default())
            }
            Err(error) => return Err(error),
        };
        if !raw.is_object() {
            return Err(io::Error::other(format!(
                "{} is not a JSON object",
                file.display()
            )));
        }
        let mut usage = BTreeMap::new();
        if let Some(records) = raw.get(USAGE_KEY) {
            if !records.is_object() {
                return Err(io::Error::other(format!(
                    "`{USAGE_KEY}` in {} is not an object",
                    file.display()
                )));
            }
            for (name, record) in records.as_object().expect("checked above") {
                // 单条记录不合法时跳过它，不影响其他记录。
                if let Ok(stat) = serde_json::from_value::<UsageStat>(record.clone()) {
                    usage.insert(name.clone(), stat);
                }
            }
        }
        let mut legacy_file = None;
        // 文件里还没有使用记录，并且早期版本的文件存在时，把旧记录并入。
        if raw.get(USAGE_KEY).is_none() {
            let legacy = file
                .parent()
                .unwrap_or(Path::new("."))
                .join(LEGACY_USAGE_FILE);
            match read_legacy_usage(&legacy) {
                Ok(records) if !records.is_empty() => {
                    for (name, stat) in records {
                        usage.entry(name).or_insert(stat);
                    }
                    legacy_file = Some(legacy);
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(error = %error, "earlier skill usage records could not be read")
                }
            }
        }
        Ok(Self {
            raw,
            usage,
            legacy_file,
        })
    }

    /// 整份写回：只替换 `skillUsage`，其余字段原样保留。先写临时文件再改名，
    /// 改名在同一卷上是原子的，中断时磁盘上留下的仍是上一次写好的内容。
    fn write(&self, file: &Path) -> io::Result<()> {
        let mut raw = self.raw.clone();
        let records: serde_json::Map<String, Value> = self
            .usage
            .iter()
            .map(|(name, stat)| (name.clone(), json!(stat)))
            .collect();
        if let Some(object) = raw.as_object_mut() {
            object.insert(USAGE_KEY.to_owned(), Value::Object(records));
        }
        if let Some(parent) = file.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let mut text = serde_json::to_string_pretty(&raw)?;
        text.push('\n');
        let temporary = file.with_extension("json.tmp");
        std::fs::write(&temporary, text)?;
        std::fs::rename(&temporary, file)?;
        if let Some(legacy) = &self.legacy_file {
            // 旧记录已经写入新位置，旧文件不再需要。删除失败不影响使用。
            let _ = std::fs::remove_file(legacy);
        }
        Ok(())
    }
}

/// 早期版本的记录文件：每行一个 JSON 对象，至少有 `skillName` 和 `timestamp`，
/// 新一点的行还带有 `usageCount`（没有时按一次计）。
fn read_legacy_usage(path: &Path) -> io::Result<BTreeMap<String, UsageStat>> {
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

/// 用户主目录，与配置模块定位全局状态文件的方式一致。
fn home_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    })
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
