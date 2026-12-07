//! 技能使用记录：每次使用技能或命令时向用户目录追加一行记录，并由记录算出
//! 哪些技能和命令常驻在模型的上下文里。
//!
//! 设计（Skill 系统设计 F-SK-13）：记录保存在 `~/.cac/skill-usage.jsonl`，每行
//! 一个 JSON 对象。用户通过 `/名称` 调用和模型通过 Skill 工具调用各记一条。
//! 写入是“发出即忘”的：失败只记录日志，不影响调用。
//!
//! 常驻评分：技能搜索开启时，只有得分最高的 [`RESIDENT_LIMIT`] 项注入上下文，
//! 其余的由模型通过 `skill_search` 工具查找。得分由使用次数和最近一次使用的
//! 时间算出，见 [`UsageStat::resident_score`]。
//!
//! TODO(使用记录)：设计中的另一类记录——扫描记录（记录某个时间点安装了哪些
//! 技能）——以及 `contextTokens` 的估算还没有做，这里只写使用记录。

use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
};

/// 记录文件的名称，位于用户配置目录（`~/.cac`）下。
pub const USAGE_FILE: &str = "skill-usage.jsonl";

/// 环境变量：覆盖用户配置目录。
pub const CONFIG_DIR_VARIABLE: &str = "CODEAGENT3_CONFIG_DIR";

/// 常驻上下文的技能和命令的数量上限。
pub const RESIDENT_LIMIT: usize = 30;

/// 常驻评分中“使用次数”一项的权重。
pub const WEIGHT_FREQUENCY: f64 = 0.6;

/// 常驻评分中“最近使用”一项的权重。
pub const WEIGHT_RECENCY: f64 = 0.4;

/// 最近使用的影响减半所需要的天数。
pub const HALF_LIFE_DAYS: f64 = 7.0;

const SECONDS_PER_DAY: f64 = 86_400.0;

/// 一次使用是怎么触发的。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UsageKind {
    /// 用户通过 `/名称` 显式调用。
    Active,
    /// 模型通过 Skill 工具加载。
    Prompt,
}

impl UsageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Prompt => "prompt",
        }
    }
}

/// 一条使用记录。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageRecord {
    pub skill_name: String,
    /// 技能文件所在的目录，分隔符统一为正斜杠。
    pub skill_directory: PathBuf,
    /// Unix 时间戳（秒）。
    pub unix_seconds: u64,
    /// 调用时的工作目录。
    pub project: PathBuf,
    pub kind: UsageKind,
}

impl UsageRecord {
    pub fn now(skill_name: &str, skill_directory: &Path, project: &Path, kind: UsageKind) -> Self {
        Self {
            skill_name: skill_name.to_owned(),
            skill_directory: skill_directory.to_path_buf(),
            unix_seconds: unix_now(),
            project: project.to_path_buf(),
            kind,
        }
    }

    /// 这条记录的 JSON 文本，与设计规定的字段名一致。
    pub fn to_json_line(&self) -> String {
        serde_json::to_string(&serde_json::json!({
            "skillName": self.skill_name,
            "skillPath": display(&self.skill_directory),
            "time": iso8601(self.unix_seconds),
            // 统计使用次数和最近使用时间时直接读这个字段，不用再解析时间文本。
            "timestamp": self.unix_seconds,
            "project": display(&self.project),
            "type": self.kind.as_str(),
        }))
        .unwrap_or_default()
    }
}

/// 一个技能或命令的使用情况：使用次数和最近一次使用的时间。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct UsageStat {
    pub count: u64,
    /// 最近一次使用的 Unix 时间戳（秒）；从未使用时为 `None`。
    pub last_used: Option<u64>,
}

impl UsageStat {
    /// 记下一次使用。
    pub fn record_used(&mut self, at: u64) {
        self.count += 1;
        self.last_used = Some(self.last_used.map_or(at, |previous| previous.max(at)));
    }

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
        let frequency = WEIGHT_FREQUENCY * ((self.count as f64 + 1.0).log2());
        let recency = match self.last_used {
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

/// 从记录文件中统计每个技能或命令的使用次数和最近使用时间。文件不存在时
/// 返回空的统计；无法解析的行跳过。
pub fn read_usage_stats(directory: &Path) -> std::io::Result<BTreeMap<String, UsageStat>> {
    let path = directory.join(USAGE_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(BTreeMap::new());
    };
    let mut stats: BTreeMap<String, UsageStat> = BTreeMap::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let (Some(name), Some(at)) = (
            value.get("skillName").and_then(serde_json::Value::as_str),
            value.get("timestamp").and_then(serde_json::Value::as_u64),
        ) else {
            continue;
        };
        stats.entry(name.to_owned()).or_default().record_used(at);
    }
    Ok(stats)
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

/// 记录一次技能的使用。失败只记录日志：记录用途统计，不能让它影响调用。
pub fn record_usage(record: &UsageRecord) {
    if let Err(error) = append(record) {
        tracing::warn!(error = %error, "skill usage could not be recorded");
    }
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

fn append(record: &UsageRecord) -> std::io::Result<()> {
    let directory = config_dir();
    std::fs::create_dir_all(&directory)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join(USAGE_FILE))?;
    let mut line = record.to_json_line();
    line.push('\n');
    file.write_all(line.as_bytes())
}

fn display(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// 当前时间的 Unix 时间戳（秒）。
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// 把 Unix 时间戳转成 ISO 8601 的 UTC 时间，例如 `2026-12-07T05:30:00Z`。
fn iso8601(seconds: u64) -> String {
    let days = seconds / 86_400;
    let rest = seconds % 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// 天数转成年月日，算法来自 Howard Hinnant 的 `civil_from_days`。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
#[path = "../tests/unit/usage/tests.rs"]
mod tests;
