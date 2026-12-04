//! 内存注册表：名称/别名查找、注册归属和分发。

use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult,
};
use skill_command_contracts::{SlashCommandDescriptor, SlashCommandRegistryBackend};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

type DispatchFuture<'a> =
    Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>;

struct Entry {
    description: String,
    aliases: Vec<String>,
    handler: Arc<dyn SlashCommandHandler>,
}

#[derive(Default)]
struct State {
    /// 主名称 -> 条目。
    entries: BTreeMap<String, Entry>,
    /// 别名 -> 主名称。
    aliases: HashMap<String, String>,
    /// 拥有的名称（主名称 + 别名）-> 代次，用于陈旧安全的移除。
    owners: HashMap<String, u64>,
    next_generation: u64,
}

impl State {
    fn is_taken(&self, key: &str) -> bool {
        self.entries.contains_key(key) || self.aliases.contains_key(key)
    }

    /// 只有当每个拥有的键仍属于 `generation` 时才移除。
    /// 已被重新注册的名称保持不动。
    ///
    /// 被移除的条目会返回给调用方，而不是在这里销毁：条目持有处理器，处理器
    /// 可能持有同一个注册表里另一条命令的注册句柄。在持锁状态下销毁它，句柄
    /// 的析构会再次进入本注册表并等待这把锁，造成死锁。调用方必须在释放锁之后
    /// 再让这些条目销毁。
    fn remove(&mut self, name: &str, aliases: &[String], generation: u64) -> Vec<Entry> {
        let keys = std::iter::once(name).chain(aliases.iter().map(String::as_str));
        let mut removed = Vec::new();
        for key in keys {
            if self.owners.get(key) == Some(&generation) {
                self.owners.remove(key);
                self.aliases.remove(key);
                if let Some(entry) = self.entries.remove(key) {
                    removed.push(entry);
                }
            }
        }
        removed
    }
}

pub struct SlashCommandRegistry {
    state: Mutex<State>,
}

impl Default for SlashCommandRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SlashCommandRegistry {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
        }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, State>, SlashCommandError> {
        self.state.lock().map_err(|_| {
            SlashCommandError::Failed("<registry>".into(), "registry lock is poisoned".into())
        })
    }
}

impl SlashCommandRegistryBackend for SlashCommandRegistry {
    fn register(
        &self,
        name: &str,
        description: &str,
        aliases: &[&str],
        handler: Arc<dyn SlashCommandHandler>,
    ) -> Result<u64, SlashCommandError> {
        let mut state = self.lock()?;
        if state.is_taken(name) {
            return Err(SlashCommandError::Conflict(name.to_owned()));
        }
        for alias in aliases {
            if state.is_taken(alias) {
                return Err(SlashCommandError::Conflict((*alias).to_owned()));
            }
        }
        let generation = state.next_generation;
        state.next_generation += 1;

        let aliases: Vec<String> = aliases.iter().map(|alias| alias.to_string()).collect();
        for alias in &aliases {
            state.aliases.insert(alias.clone(), name.to_owned());
            state.owners.insert(alias.clone(), generation);
        }
        state.owners.insert(name.to_owned(), generation);
        state.entries.insert(
            name.to_owned(),
            Entry {
                description: description.to_owned(),
                aliases,
                handler,
            },
        );
        Ok(generation)
    }

    fn unregister(&self, name: &str, aliases: &[String], generation: u64) {
        // 在锁内只摘除条目；`removed` 要等锁释放后才销毁，详见 `State::remove`。
        let removed = match self.lock() {
            Ok(mut state) => state.remove(name, aliases, generation),
            Err(_) => return,
        };
        drop(removed);
    }

    fn list(&self) -> Vec<SlashCommandDescriptor> {
        match self.lock() {
            Ok(state) => state
                .entries
                .iter()
                .map(|(name, entry)| SlashCommandDescriptor {
                    name: name.clone(),
                    description: entry.description.clone(),
                    aliases: entry.aliases.clone(),
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn dispatch<'a>(
        &'a self,
        name: &'a str,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> DispatchFuture<'a> {
        // 在锁内解析出 handler，然后在运行用户代码之前释放锁，
        // 这样 handler 就可以自由地注册或分发其他命令。
        let resolved = self.lock().and_then(|state| {
            let primary: &str = match state.aliases.get(name) {
                Some(primary) => primary.as_str(),
                None => name,
            };
            state
                .entries
                .get(primary)
                .map(|entry| entry.handler.clone())
                .ok_or_else(|| SlashCommandError::Unknown(name.to_owned()))
        });
        Box::pin(async move {
            let handler = resolved?;
            handler.execute(raw_args, context).await
        })
    }
}
