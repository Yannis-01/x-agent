//! 按会话登记已读文件，供 Write 覆盖与 Edit 修改前检查。
//!
//! 只记录路径，不记录版本：Edit 和 Write 自身会改变文件版本，带版本校验会让
//! “读一次、连续编辑多次”在第二次失败。并发修改由两个工具已有的版本守卫负责。

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::Mutex,
};

/// 每个会话最多保留的路径数，超出时淘汰最早登记的路径。
const PER_SESSION_LIMIT: usize = 1024;

#[derive(Default)]
struct Sessions {
    by_session: HashMap<String, VecDeque<PathBuf>>,
}

/// 一个套件代次内共享的已读登记表。
#[derive(Default)]
pub(crate) struct ReadRegistry {
    sessions: Mutex<Sessions>,
}

impl ReadRegistry {
    /// 登记一次成功读取。同一路径重复读取不会占用新的名额。
    pub(crate) fn record(&self, session: &str, path: &Path) {
        let mut sessions = self.sessions.lock().expect("read registry poisoned");
        let paths = sessions.by_session.entry(session.to_owned()).or_default();
        if paths.iter().any(|known| known == path) {
            return;
        }
        if paths.len() >= PER_SESSION_LIMIT {
            paths.pop_front();
        }
        paths.push_back(path.to_path_buf());
    }

    /// 该会话是否读过这个路径。没有会话编号的调用无处登记，也不受检查。
    pub(crate) fn has_read(&self, session: Option<&str>, path: &Path) -> bool {
        let Some(session) = session else {
            return true;
        };
        let sessions = self.sessions.lock().expect("read registry poisoned");
        sessions
            .by_session
            .get(session)
            .is_some_and(|paths| paths.iter().any(|known| known == path))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/read_registry.rs"]
mod tests;
