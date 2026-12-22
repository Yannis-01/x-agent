//! 内存注册表：名称/别名查找、注册归属和分发。

use cordis_plugin_sdk::Context;
use skill_command_contracts::{
    SlashCommandBeforeSubmitArgs, SlashCommandBeforeSubmitEvent, SlashCommandContext,
    SlashCommandError, SlashCommandHandler, SlashCommandResult,
};
use skill_command_contracts::{
    SlashCommandDescriptor, SlashCommandOrigin, SlashCommandRegistryBackend,
};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, atomic::Ordering},
};

type DispatchFuture<'a> =
    Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>;

struct Entry {
    description: String,
    aliases: Vec<String>,
    handler: Arc<dyn SlashCommandHandler>,
    /// 登记这条注册的来源。名称归哪一方以它为准，见 `SlashCommandOrigin`。
    origin: SlashCommandOrigin,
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
    /// 注册表所属的代次已经退役。此后不再接纳新的注册和调用。
    ///
    /// 退役时服务的发布已被撤回，但已经拿到服务引用的调用方仍能调用它，
    /// 贡献方手里的注册句柄也还在。不置位的话，这份注册表会继续受理新调用。
    retired: bool,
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

    /// 标记注册表已退役，并摘除全部注册。被摘除的条目返回给调用方，同样
    /// 必须在锁释放之后再销毁，原因见 [`Self::remove`]。
    fn retire(&mut self) -> Vec<Entry> {
        self.retired = true;
        self.aliases.clear();
        self.owners.clear();
        // `BTreeMap` 没有 `drain`：把整张表换成一个空表，再取出原来的条目。
        std::mem::take(&mut self.entries).into_values().collect()
    }
}

/// 斜杠命令的注册表：保存名称到处理程序的对应关系，并按名称分派调用。
pub struct SlashCommandRegistry {
    state: Mutex<State>,
    /// 已被接纳、处理程序尚未结束的调用数量，见 `InFlight`。
    in_flight: std::sync::atomic::AtomicUsize,
    /// 有调用结束时唤醒正在等待的退役。
    drained: tokio::sync::Notify,
    /// 发出提交前挂点用的上下文；单元测试等没有宿主上下文的场合为空，此时不发事件。
    context: Option<Context>,
}

impl Default for SlashCommandRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SlashCommandRegistry {
    /// 创建一个还没有登记任何命令的空注册表。
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            drained: tokio::sync::Notify::new(),
            context: None,
        }
    }

    /// 创建一个带宿主上下文的空注册表：提交命令内容前会发出 `slash.before_submit`。
    pub fn with_context(context: Context) -> Self {
        Self {
            context: Some(context),
            ..Self::new()
        }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, State>, SlashCommandError> {
        self.state.lock().map_err(|_| {
            SlashCommandError::Failed("<registry>".into(), "registry lock is poisoned".into())
        })
    }
}

impl SlashCommandRegistryBackend for SlashCommandRegistry {
    // `register` uses the trait's default, which forwards here with `Other`.
    fn register_as(
        &self,
        name: &str,
        description: &str,
        aliases: &[&str],
        origin: SlashCommandOrigin,
        handler: Arc<dyn SlashCommandHandler>,
    ) -> Result<u64, SlashCommandError> {
        let mut state = self.lock()?;
        if state.retired {
            return Err(SlashCommandError::Failed(
                name.to_owned(),
                "registry is retired".to_owned(),
            ));
        }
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
                origin,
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

    fn update_description(&self, name: &str, generation: u64, description: &str) -> bool {
        // 只改已有条目里的一个字段，不创建也不销毁任何条目，所以没有在锁内
        // 析构处理器的问题。
        let Ok(mut state) = self.lock() else {
            return false;
        };
        if state.owners.get(name) != Some(&generation) {
            return false;
        }
        let Some(entry) = state.entries.get_mut(name) else {
            return false;
        };
        entry.description = description.to_owned();
        true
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
                    origin: entry.origin,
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
        // 这次调用已被接纳：记入在途数量，退役时要等它结束。计数在锁内
        // 增加，与退役时“关上接纳”的时刻互斥，所以退役看到的数量是准确的。
        let resolved = self.lock().and_then(|state| {
            // 退役后不再受理新调用：已经拿到服务引用的调用方仍然能调用到这里，
            // 而注册表里的条目在退役时已经全部摘除，这里给出明确的原因。
            if state.retired {
                return Err(SlashCommandError::Failed(
                    name.to_owned(),
                    "registry is retired".to_owned(),
                ));
            }
            let primary: &str = match state.aliases.get(name) {
                Some(primary) => primary.as_str(),
                None => name,
            };
            let handler = state
                .entries
                .get(primary)
                .map(|entry| entry.handler.clone())
                .ok_or_else(|| SlashCommandError::Unknown(name.to_owned()))?;
            self.in_flight.fetch_add(1, Ordering::SeqCst);
            Ok((handler, primary.to_owned()))
        });
        // 守卫必须在计数增加之后立即创建，而不是等到这个 Future 第一次被轮询：
        // 调用方可能在轮询之前就丢弃它，那时计数已经加了，却没有任何东西会把它
        // 减回去，退役就会一直等待。守卫跟着 Future 一起被丢弃时会把计数减回去；
        // Future 从未被创建（解析失败）时没有计数需要减。
        let call = resolved.as_ref().ok().map(|_| InFlight(self));
        Box::pin(async move {
            let (handler, primary_name) = resolved?;
            // 处理程序由这个 Future 持有，在锁外运行。守卫保证无论它正常结束、
            // 返回错误还是被取消，在途数量都会减回去并唤醒正在等待的退役。
            let _call = call;
            let result = handler.execute(raw_args, context).await;
            // 只有要提交给模型的内容才经过改写挂点。直接展示给用户的文本不进模型，
            // 改写它没有意义，原样返回。
            let content = match result {
                Ok(SlashCommandResult::Submit(content)) => content,
                other => return other,
            };
            // 没有宿主上下文时（例如单元测试）跳过挂点，行为与改动前相同。
            let Some(host) = &self.context else {
                return Ok(SlashCommandResult::Submit(content));
            };
            let args = Arc::new(SlashCommandBeforeSubmitArgs {
                // 交给监听者的是解析别名后的主名称，与旧 CodeAgent 的行为一致；
                // 用户输入的别名只用于错误提示。
                name: primary_name.clone(),
                raw_args: raw_args.to_owned(),
                session_id: context.session_id.map(str::to_owned),
                directory: context
                    .directory
                    .map(|directory| directory.to_string_lossy().into_owned()),
                content: content.clone(),
            });
            let rewritten = host
                .clone()
                // 终点取链上传下来的 content：这样 Around 监听者用 next.run 传入的新
                // 参数、以及 Mapper 监听者对 args 的改写，都能成为最终内容。
                .waterfall::<SlashCommandBeforeSubmitEvent, _, _>(
                    args,
                    move |args| async move { Ok(args.content.clone()) },
                )
                .await;
            Ok(SlashCommandResult::Submit(match rewritten {
                Ok(content) => content,
                Err(error) => {
                    // 挂点出错时保留处理程序给出的内容，不让扩展故障吞掉这次调用。
                    agent_telemetry::event!(Warn, "slash before-submit hook failed");
                    tracing::warn!(
                        command = %name,
                        error = %error,
                        "slash before-submit hook failed"
                    );
                    content
                }
            }))
        })
    }

    fn retire(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            // 先摘除条目并关上接纳：此后不会再有调用被记入在途数量。
            let retired = match self.lock() {
                Ok(mut state) => state.retire(),
                Err(_) => return,
            };
            drop(retired);
            // 再等已经在执行的处理程序结束。它们由各自调用方的 Future 持有，
            // 这里只能等数量归零，不能也不应取消它们。
            //
            // 每次醒来都重新读取计数：`notified()` 之后的调用如果在订阅之前就
            // 已经把计数减到零并发出通知，这次通知不会被收到，所以醒来后必须
            // 自己再检查一次，而不是假定计数仍然大于零。
            while self.in_flight.load(Ordering::SeqCst) > 0 {
                self.drained.notified().await;
            }
        })
    }
}

/// 一次在途调用：离开作用域时把在途数量减回去，并唤醒正在等待的退役。
struct InFlight<'a>(&'a SlashCommandRegistry);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
        // 唤醒所有等待者，而不是只唤醒一个：可能有多个退役在同时等待，只唤醒
        // 一个的话，其余的会一直挂起。
        self.0.drained.notify_waiters();
    }
}
