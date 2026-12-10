//! `session-prompt-history` 的业务实现：用户级输入历史 `<config_home>/history.jsonl`。
//!
//! 这里只负责存储与选取，不处理 HTTP 与插件生命周期：端点见
//! [`crate::api::history`]，Cordis 适配见 `crate::plugin::prompt_history`。
//!
//! 数据按项目目录分区存放：每行一条记录，写入方给出工作目录，查询方按同一目录取回。
//! 历史只追加，因此读取只取文件尾部窗口——按 Ctrl+R 检索的是最近的输入，不是整份文件。

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

/// 查询不带 `limit` 时返回的条数。
pub const DEFAULT_LIMIT: i64 = 100;

/// 一次查询允许返回的最大条数，与契约里的 `maximum` 一致。
pub const MAX_LIMIT: i64 = 500;

/// 历史文件在同一次读取中装入内存的尾部窗口。
///
/// 历史文件只追加、不重写，最近的输入一定落在尾部；固定窗口让查询的读取成本不随文件增长。
const READ_WINDOW: u64 = 4 * 1024 * 1024;

/// 用户级配置根下的历史文件名。
const FILE_NAME: &str = "history.jsonl";

/// 一条已落盘的输入历史。
///
/// 字段名与 `history.jsonl` 的既有格式一致（`sessionId` 用驼峰）。新增字段不参与反序列化的
/// 拒绝规则：写入方可能附带 `pastes` 等本地数据，读取时忽略即可。
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    /// 用户输入的显示文本，含 `!` `/` 等模式前缀。
    pub display: String,
    /// 提交时刻的毫秒 epoch。
    pub timestamp: f64,
    /// 提交时所在的会话；只用于排序，不参与过滤。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// 提交时的工作目录，查询按它过滤项目。
    ///
    /// 缺省为空串：这一行能与任何目录比对失败，于是旧写入方留下的无目录记录不会被误算进项目。
    #[serde(default)]
    pub directory: String,
}

impl HistoryEntry {
    /// 用当前时刻构造一条待写入的条目。
    pub fn now(
        display: impl Into<String>,
        directory: impl Into<String>,
        session_id: Option<String>,
    ) -> Self {
        Self {
            display: display.into(),
            timestamp: now_millis(),
            session_id,
            directory: directory.into(),
        }
    }
}

/// 当前时刻的毫秒 epoch；系统时钟早于 Unix 纪元时退化为 0。
fn now_millis() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as f64)
        .unwrap_or_default()
}

/// 项目级输入历史：一个 JSONL 文件，读写都切到阻塞线程池执行。
pub struct PromptHistory {
    root: PathBuf,
    /// 串行化追加，避免并发写入在同一行上交错。
    appending: Mutex<()>,
}

impl PromptHistory {
    /// 以用户级配置根构造仓储；文件路径是 `<root>/history.jsonl`。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            appending: Mutex::new(()),
        }
    }

    /// 历史文件路径。
    pub fn path(&self) -> PathBuf {
        self.root.join(FILE_NAME)
    }

    /// 追加一条输入历史。
    ///
    /// 空白输入按入参错误拒绝，不写入。目录不存在时先创建。写入在返回前交给操作系统，
    /// 因此进程退出不会丢失已经返回成功的条目。
    pub async fn record(&self, entry: HistoryEntry) -> io::Result<()> {
        if entry.display.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "history entry display must not be blank",
            ));
        }
        let path = self.path();
        let line = serde_json::to_string(&entry).map_err(io::Error::other)?;
        // 守卫留在当前任务里：`spawn_blocking` 的闭包无法把它带进阻塞线程。
        let _appending = self.appending.lock().await;
        blocking(move || append_line(&path, &line)).await
    }

    /// 取某个目录下的输入历史。
    ///
    /// 返回最新在前的条目，`session_id` 命中的条目整体排在前面（只在排序上生效）；无法解析的
    /// 行被跳过，`limit` 为 0 时返回空列表。
    pub async fn recent(
        &self,
        directory: &str,
        session_id: Option<&str>,
        limit: usize,
    ) -> io::Result<Vec<HistoryEntry>> {
        let path = self.path();
        let directory = normalize_directory(directory).to_owned();
        let session_id = session_id.map(str::to_owned);
        blocking(move || {
            let entries = read_entries(&path)?;
            Ok(select(entries, &directory, session_id.as_deref(), limit))
        })
        .await
    }
}

/// 把一次文件操作放到阻塞线程池，`JoinError` 折叠成 I/O 错误。
async fn blocking<T, F>(operation: F) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> io::Result<T> + Send + 'static,
{
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|error| io::Error::other(error.to_string()))?
}

/// 追加一行并落盘。
fn append_line(path: &Path, line: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(line.as_bytes())?;
    file.write_all(b"\n")?;
    file.flush()
}

/// 读取历史文件：文件不存在视为空，超出窗口时只取尾部。
fn read_entries(path: &Path) -> io::Result<Vec<HistoryEntry>> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let length = file.metadata()?.len();
    let truncated = length > READ_WINDOW;
    if truncated {
        file.seek(SeekFrom::Start(length - READ_WINDOW))?;
    }
    let mut buffer = Vec::new();
    file.read_to_end(&mut buffer)?;
    Ok(parse_entries(&buffer, truncated))
}

/// 逐行解析；`truncated` 表示内容从中间开始，首行是半行应当丢弃。
fn parse_entries(bytes: &[u8], truncated: bool) -> Vec<HistoryEntry> {
    let text = String::from_utf8_lossy(bytes);
    // 窗口起点可能落在某行中间：丢弃到第一个换行为止，剩下都是完整行。
    let text = match (truncated, text.find('\n')) {
        (true, Some(boundary)) => &text[boundary + 1..],
        (true, None) => "",
        (false, _) => text.as_ref(),
    };
    text.lines()
        .filter_map(|line| serde_json::from_str::<HistoryEntry>(line).ok())
        .collect()
}

/// 过滤目录、排序并截断。
fn select(
    mut entries: Vec<HistoryEntry>,
    directory: &str,
    session_id: Option<&str>,
    limit: usize,
) -> Vec<HistoryEntry> {
    entries.retain(|entry| normalize_directory(&entry.directory) == directory);
    entries.sort_by(|left, right| {
        let left_current = is_current(left, session_id);
        let right_current = is_current(right, session_id);
        // 当前会话优先，其次时间戳大的在前；`total_cmp` 给出全序，不会 panic。
        right_current
            .cmp(&left_current)
            .then_with(|| sort_timestamp(right).total_cmp(&sort_timestamp(left)))
    });
    entries.truncate(limit);
    entries
}

/// 排序用的时间戳：`NaN` 说明这一行的时间戳已损坏，按最旧处理，不让它顶到检索结果最前面。
/// 无穷大保持原样（正的排最前、负的排最后），仍然有确定的全序。
fn sort_timestamp(entry: &HistoryEntry) -> f64 {
    if entry.timestamp.is_nan() {
        f64::NEG_INFINITY
    } else {
        entry.timestamp
    }
}

/// 条目是否属于请求指定的会话。
fn is_current(entry: &HistoryEntry, session_id: Option<&str>) -> bool {
    match (entry.session_id.as_deref(), session_id) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

/// 去掉末尾路径分隔符；整串都是分隔符时保留原值（根目录）。
fn normalize_directory(directory: &str) -> &str {
    let trimmed = directory.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        directory
    } else {
        trimmed
    }
}

#[cfg(test)]
#[path = "../../tests/unit/prompt_history/store/tests.rs"]
mod tests;
