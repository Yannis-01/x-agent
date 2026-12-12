//! 技能和命令的文件头里的钩子。
//!
//! 文件头的 `hooks` 与设置文件里的钩子写法相同：事件名对应一组匹配块。资产在
//! 某个会话里被加载时（用户输入 `/名称`，或者模型通过 Skill 工具加载），这些
//! 钩子以“来自文件头”的来源登记到这个会话上，在会话期间一直有效。标记了
//! `once` 的钩子由钩子模块在第一次成功执行之后移除。这与重构前的行为相同。
//!
//! 登记由钩子模块完成，这里做三件事：
//!
//! - 把文件头里的钩子整理成钩子模块读取登记时使用的形式；
//! - 记住每个会话里登记过的资产，同一个资产在同一个会话里不重复登记；
//! - 资产的钩子内容变化之后，先撤销旧的登记，再登记新的。
//!
//! 登记的接口是 [`SkillCatalogBackend::load_for_session`] 和
//! [`CommandCatalogBackend::load_for_session`]，由命令目录和技能目录实现。

use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Context, ServiceVisibility};
use hook_management_contracts::services::CodeAgentHooksService;
use hook_management_contracts::{
    HookDialect, HookDisposer, HookError, HookLevel, HookOrigin, HookRegistration, HookScope,
    HookSourceKind,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::ExtensionScope;

/// 文件头里带有钩子的资产的种类。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrontmatterKind {
    /// 技能。
    Skill,
    /// 命令。
    Command,
}

impl FrontmatterKind {
    /// 名称前缀，用在登记的来源编号里。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Command => "command",
        }
    }
}

/// 一个资产的文件头里的钩子，以及登记时需要的资产信息。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrontmatterHooks {
    /// 资产的种类。
    pub kind: FrontmatterKind,
    /// 资产的名称。
    pub name: String,
    /// 资产的来源。
    pub scope: ExtensionScope,
    /// 资产所在的目录。钩子里的相对路径以它为基准。
    pub directory: PathBuf,
    /// 文件头里的钩子：事件名对应一组匹配块。
    pub hooks: BTreeMap<String, Vec<Value>>,
}

impl FrontmatterHooks {
    /// 是否没有钩子。
    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }

    /// 钩子内容的摘要。内容相同的摘要相同。
    fn content_hash(&self) -> String {
        // 映射和 JSON 对象都按名称排序，所以同一段钩子每次得到相同的文本。
        let text = self
            .hooks
            .iter()
            .fold(String::new(), |mut text, (event, blocks)| {
                let _ = write!(text, "{event}\u{1f}{}\u{1f}", Value::Array(blocks.clone()));
                text
            });
        let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        });
        format!("{hash:016x}")
    }

    /// 整理成钩子模块读取的登记。钩子模块要求 `cwd` 是绝对路径。
    pub fn registration(&self, session_id: &str) -> Result<HookRegistration, HookError> {
        let settings = json!({
            "hooks": serde_json::to_value(&self.hooks)
                .map_err(|error| HookError::Invalid(format!("hooks cannot be read: {error}")))?
        });
        let cwd = if self.directory.is_absolute() {
            self.directory.clone()
        } else {
            std::env::current_dir()
                .map_err(|_| HookError::Invalid("absolute cwd required".to_owned()))?
        };
        let level = match self.scope {
            ExtensionScope::Project | ExtensionScope::Plugin(_) | ExtensionScope::Builtin => {
                HookLevel::Project
            }
            ExtensionScope::Compat(_)
            | ExtensionScope::Local
            | ExtensionScope::User
            | ExtensionScope::Additional => HookLevel::User,
        };
        Ok(HookRegistration {
            origin: HookOrigin {
                dialect: HookDialect::CodeAgent,
                id: format!("{}:{}", self.kind.as_str(), self.name),
                level,
                kind: HookSourceKind::Frontmatter,
                cwd,
                session_id: Some(session_id.to_owned()),
                content_hash: self.content_hash(),
                security: false,
            },
            settings,
        })
    }
}

/// 从一个资产的定义里取出文件头里的钩子，用于登记。没有钩子，或者钩子无法
/// 整理成钩子模块读取的形式时返回 `None`。
pub fn frontmatter_hooks_of(
    kind: FrontmatterKind,
    name: &str,
    scope: ExtensionScope,
    directory: &std::path::Path,
    hooks: &BTreeMap<String, Vec<serde_yaml::Value>>,
) -> Option<FrontmatterHooks> {
    if hooks.is_empty() {
        return None;
    }
    let hooks = serde_json::to_value(hooks).ok()?;
    Some(FrontmatterHooks {
        kind,
        name: name.to_owned(),
        scope,
        directory: directory.to_path_buf(),
        hooks: serde_json::from_value(hooks).ok()?,
    })
}

/// 在运行时查找钩子服务的方式。
///
/// 钩子插件晚于技能和命令的插件挂载，插件激活时取不到它的句柄，只能在登记
/// 钩子时查找。用 [`lookup_hook_service`] 从插件保存的上下文创建。
pub type HookServiceLookup = Arc<dyn Fn() -> Option<Arc<CodeAgentHooksService>> + Send + Sync>;

/// 创建一个查找钩子服务的方式。`context` 是插件在激活时保存的上下文。
pub fn lookup_hook_service(context: &Context) -> HookServiceLookup {
    let context = context.clone();
    Arc::new(move || {
        context
            .reflect()
            .get::<CodeAgentHooksService>(ServiceVisibility::Published)
            .ok()
            .flatten()
    })
}

/// 把资产的文件头里的钩子登记到会话上，并记住每个会话里登记过的资产。
///
/// 类型本身不依赖 Cordis，可以在任何线程上使用；查找钩子服务的方式由插件
/// 通过 [`Self::set_hook_lookup`] 提供。
#[derive(Default)]
pub struct FrontmatterHookRegistry {
    lookup: Mutex<Option<HookServiceLookup>>,
    /// 会话和资产到登记凭据的对应关系，以及登记时钩子内容的摘要。
    registered: Mutex<BTreeMap<(String, String), (String, HookDisposer)>>,
    warned: AtomicBool,
}

impl FrontmatterHookRegistry {
    /// 创建一个还没有设置查找方式的登记表。
    pub const fn new() -> Self {
        Self {
            lookup: Mutex::new(None),
            registered: Mutex::new(BTreeMap::new()),
            warned: AtomicBool::new(false),
        }
    }

    /// 设置查找钩子服务的方式。
    pub fn set_hook_lookup(&self, lookup: HookServiceLookup) {
        *self.lock(&self.lookup) = Some(lookup);
    }

    /// 把 `hooks` 登记到 `session_id` 对应的会话上。
    ///
    /// 返回是否完成了一次新的登记：资产没有钩子、钩子内容与这个会话上已有的
    /// 登记相同、或者钩子服务不可用时返回 `false`。
    pub fn register(&self, hooks: &FrontmatterHooks, session_id: &str) -> bool {
        if hooks.is_empty() || session_id.is_empty() {
            return false;
        }
        let lookup = self.lock(&self.lookup).clone();
        let Some(service) = lookup.and_then(|lookup| lookup()) else {
            if !self.warned.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    kind = hooks.kind.as_str(),
                    name = %hooks.name,
                    "frontmatter hooks were not registered: the hook service is not available"
                );
            }
            return false;
        };
        let key = (session_id.to_owned(), hooks.name.clone());
        let hash = hooks.content_hash();
        {
            let registered = self.lock(&self.registered);
            // 内容没有变化时保留已有的登记：标记了 `once` 的钩子已经执行过，不重复登记。
            if registered
                .get(&key)
                .is_some_and(|(known, _)| known == &hash)
            {
                return false;
            }
        }
        let registration = match hooks.registration(session_id) {
            Ok(registration) => registration,
            Err(error) => {
                tracing::warn!(kind = hooks.kind.as_str(), name = %hooks.name, error = ?error, "frontmatter hooks were not registered");
                return false;
            }
        };
        // 先撤销同一个资产在这个会话上的旧登记，再登记新的。
        if let Some((_, previous)) = self.lock(&self.registered).remove(&key) {
            let _ = previous.dispose();
        }
        match service.0.register(
            HookScope::Session {
                session_id: session_id.to_owned(),
            },
            vec![registration],
        ) {
            Ok(disposer) => {
                self.lock(&self.registered).insert(key, (hash, disposer));
                true
            }
            Err(error) => {
                tracing::warn!(kind = hooks.kind.as_str(), name = %hooks.name, error = ?error, "frontmatter hooks were not registered");
                false
            }
        }
    }

    /// 已经登记的会话和资产的数量。
    pub fn len(&self) -> usize {
        self.lock(&self.registered).len()
    }

    /// 是否没有任何登记。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock<'a, T>(&self, mutex: &'a Mutex<T>) -> std::sync::MutexGuard<'a, T> {
        // 登记表只做读写，不会在持有句柄时panic；句柄中毒时数据仍然完整。
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
