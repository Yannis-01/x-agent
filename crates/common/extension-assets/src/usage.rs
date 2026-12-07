//! 技能使用记录：每次使用技能时向用户目录追加一行记录。
//!
//! 设计（Skill 系统设计 F-SK-13）：记录保存在 `~/.cac/skill-usage.jsonl`，每行
//! 一个 JSON 对象。用户通过 `/名称` 调用和模型通过 Skill 工具调用各记一条。
//! 写入是“发出即忘”的：失败只记录日志，不影响调用。
//!
//! TODO(使用记录)：设计中的另一类记录——扫描记录（记录某个时间点安装了哪些
//! 技能）——以及 `contextTokens` 的估算还没有做，这里只写使用记录。

use std::{
    io::Write,
    path::{Path, PathBuf},
};

/// 记录文件的名称，位于用户配置目录（`~/.cac`）下。
pub const USAGE_FILE: &str = "skill-usage.jsonl";

/// 环境变量：覆盖用户配置目录。
pub const CONFIG_DIR_VARIABLE: &str = "CODEAGENT3_CONFIG_DIR";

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
            "project": display(&self.project),
            "type": self.kind.as_str(),
        }))
        .unwrap_or_default()
    }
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

fn unix_now() -> u64 {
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
