//! transcript-jsonl 的路径布局与会话 / 代理 ID 校验。
//!
//! 文件布局（设计稿 3.1.6）：会话转录
//! `{config_home}/projects/{sanitize_path(working_directory)}/{session_id}.jsonl`，
//! 会话目录 `{project_dir}/{session_id}/`，子代理转录 `{session_dir}/subagents/agent-{agent_id}.jsonl`。
//! 本模块只做纯路径运算与目录扫描：不写文件、不做异步。

use context_management_contracts::session_management::session::transcript::transcript::TranscriptError;
use core_contracts::SessionId;
use std::fs;
use std::path::{Path, PathBuf};

const LOG_TARGET: &str = "codeagent_transcript_jsonl";

/// 是否为 UUID 形状：长 36，第 8/13/18/23 位为 `-`，其余 32 位均为 ASCII 十六进制（大小写不敏感）。
/// 只校验形状，不校验版本位与变体位。
fn is_uuid_shape(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

/// 会话服务默认 ID：`session-<毫秒>-<6 位十六进制>`。只接受这一形状，避免把任意文本拼进路径。
fn is_generated_session_id(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("session-") else {
        return false;
    };
    let Some((millis, suffix)) = rest.rsplit_once('-') else {
        return false;
    };
    !millis.is_empty()
        && millis.bytes().all(|byte| byte.is_ascii_digit())
        && suffix.len() == 6
        && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// 校验会话 ID 为 UUID 形状（8-4-4-4-12 十六进制，大小写不敏感）。
///
/// 非法 ID 返回 [`TranscriptError::BackendUnavailable`]；必须在把 ID 拼进路径之前调用，
/// 以拦住 `../x` 之类的目录穿越输入。
pub fn validate_session_id(session_id: &SessionId) -> Result<(), TranscriptError> {
    if is_uuid_shape(session_id.as_str()) || is_generated_session_id(session_id.as_str()) {
        Ok(())
    } else {
        tracing::debug!(target: LOG_TARGET, %session_id, "invalid session id");
        Err(TranscriptError::BackendUnavailable {
            session_id: session_id.as_str().to_string(),
        })
    }
}

/// 校验子代理 ID 非空且每个字符都在 `[0-9a-fA-F-]` 内。
///
/// 非法 ID 返回 [`TranscriptError::BackendError`]，其中 `session_id` 置空：代理 ID 不隶属于具体会话。
pub fn validate_agent_id(agent_id: &str) -> Result<(), TranscriptError> {
    let valid = !agent_id.is_empty()
        && agent_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-');
    if valid {
        Ok(())
    } else {
        tracing::debug!(target: LOG_TARGET, %agent_id, "invalid agent id");
        Err(TranscriptError::BackendError {
            session_id: String::new(),
            reason: format!("invalid agent id: {agent_id}"),
        })
    }
}

/// 把工作目录净化成单段目录名：保留 `[A-Za-z0-9_-]`，其余字节一律替换为 `-`。
///
/// 盘符冒号、路径分隔符与 `..` 都不会原样保留，结果既不会产生子目录也不会越界；
/// 空路径返回 `"-"`，避免空目录名。
pub fn sanitize_path(path: &Path) -> String {
    let mut sanitized = String::with_capacity(path.as_os_str().len());
    for byte in path.to_string_lossy().bytes() {
        let kept = byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
        sanitized.push(if kept { char::from(byte) } else { '-' });
    }
    if sanitized.is_empty() {
        sanitized.push('-');
    }
    sanitized
}

/// transcript-jsonl 的磁盘布局：所有路径都挂在 `{config_home}/projects` 之下。
#[derive(Debug, Clone)]
pub struct Layout {
    projects_root: PathBuf,
}

impl Layout {
    /// `projects_root = config_home.join("projects")`；只做路径运算，不创建目录。
    pub fn new(config_home: impl AsRef<Path>) -> Self {
        Self {
            projects_root: config_home.as_ref().join("projects"),
        }
    }

    /// 所有项目目录的根：`{config_home}/projects`。
    pub fn projects_root(&self) -> &Path {
        &self.projects_root
    }

    /// 工作目录对应的项目目录：`{projects_root}/{sanitize_path(working_directory)}`。
    pub fn project_dir(&self, working_directory: &Path) -> PathBuf {
        self.projects_root.join(sanitize_path(working_directory))
    }

    /// 会话转录文件：`{project_dir}/{session_id}.jsonl`。
    pub fn session_file(&self, working_directory: &Path, session_id: &str) -> PathBuf {
        self.project_dir(working_directory)
            .join(format!("{session_id}.jsonl"))
    }

    /// 会话目录：`{project_dir}/{session_id}`。
    pub fn session_dir(&self, working_directory: &Path, session_id: &str) -> PathBuf {
        self.project_dir(working_directory).join(session_id)
    }

    /// 子代理转录文件：`{session_dir}/subagents/agent-{agent_id}.jsonl`。
    ///
    /// 后端对子代理文件的路径统一从已登记会话的 `dir` 派生（对采纳的会话同样可用），
    /// 不经本方法；它只用于钉住路径公式，仅供测试。
    #[cfg(test)]
    pub fn agent_file(
        &self,
        working_directory: &Path,
        session_id: &str,
        agent_id: &str,
    ) -> PathBuf {
        self.session_dir(working_directory, session_id)
            .join("subagents")
            .join(format!("agent-{agent_id}.jsonl"))
    }

    /// 在所有项目目录中查找会话转录 `projects/*/{session_id}.jsonl`，
    /// 供未在本进程创建的会话定位既有文件。
    ///
    /// 调用方须先通过 [`validate_session_id`]：本方法只做扫描，没有错误通道。
    /// 多个命中取 mtime 最新者，mtime 相等取字母序后者，保证结果确定。
    pub fn find_session_file(&self, session_id: &str) -> Option<PathBuf> {
        self.find_newest(Path::new(&format!("{session_id}.jsonl")))
    }

    /// 在所有项目目录中查找子代理转录 `projects/*/{session_id}/subagents/agent-{agent_id}.jsonl`。
    ///
    /// 调用方须先通过 [`validate_session_id`] 与 [`validate_agent_id`]；
    /// 多个命中时的取舍规则同 [`Self::find_session_file`]。
    pub fn find_agent_file(&self, session_id: &str, agent_id: &str) -> Option<PathBuf> {
        self.find_newest(
            &Path::new(session_id)
                .join("subagents")
                .join(format!("agent-{agent_id}.jsonl")),
        )
    }

    /// `projects_root` 下的全部一级子目录，按字母序；`projects_root` 不存在时为空。
    pub fn project_dirs(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(&self.projects_root) else {
            return Vec::new();
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        dirs.sort();
        dirs
    }

    /// 在每个项目目录下解析 `relative`，只认普通文件；多个命中取 mtime 最新者（相等取字母序后者）。
    /// 读不到 mtime 的候选排在所有带 mtime 的候选之后。
    fn find_newest(&self, relative: &Path) -> Option<PathBuf> {
        self.project_dirs()
            .into_iter()
            .map(|dir| dir.join(relative))
            .filter_map(|candidate| {
                let metadata = fs::metadata(&candidate).ok()?;
                if !metadata.is_file() {
                    return None;
                }
                Some((metadata.modified().ok(), candidate))
            })
            .max_by(|(a_mtime, a_path), (b_mtime, b_path)| {
                a_mtime.cmp(b_mtime).then_with(|| a_path.cmp(b_path))
            })
            .map(|(_, path)| path)
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/transcript_jsonl/layout/tests.rs"]
mod tests;
