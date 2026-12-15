//! 固定返回单段系统提示词的 `ContextPromptApi` 测试替身。
//!
//! 多个测试二进制共用：`context` 的请求组装与附件收集的端到端用例都需要一个
//! 不依赖真实 context-prompt 插件的提示词服务。

use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use context_management_contracts::BoxFuture;
use context_management_contracts::SessionId;
use context_management_contracts::context::service::ContextPromptService;
use context_management_contracts::context::{
    ContextPromptApi, HookHandle, PostSystemPromptHook, PromptError, PromptOpts, PromptSection,
    PromptSectionHandle,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};

pub struct PromptState {
    text: String,
    include_cwd: bool,
    /// `true` 时失效请求回报失败：用于确认删除会话不被缓存清理失败拖累。
    fail_invalidate: bool,
    /// 每次组装收到的选项；断言在回调之外进行。
    seen: Mutex<Option<PromptOpts>>,
    /// 收到失效请求的会话；用于确认删除会话时缓存被清。
    invalidated: Mutex<Vec<SessionId>>,
    /// 已注册的系统提示词段落；组装时按注册顺序求值并追加，名字供断言使用。
    sections: Mutex<Vec<PromptSection>>,
}

/// 固定返回单段系统提示的 `ContextPromptApi` 假实现。
#[derive(Clone)]
pub struct FakePrompt(Arc<PromptState>);

impl FakePrompt {
    pub fn new(text: &str) -> Self {
        Self::build(text, false, false)
    }

    /// 把会话 cwd 作为额外段落拼进提示词：用于确认 cwd 真的流到了提示词组装。
    pub fn with_cwd(text: &str) -> Self {
        Self::build(text, true, false)
    }

    /// 失效请求一律失败：用于确认 `delete_session_context` 仍成功返回。
    pub fn with_failing_invalidate(text: &str) -> Self {
        Self::build(text, false, true)
    }

    fn build(text: &str, include_cwd: bool, fail_invalidate: bool) -> Self {
        Self(Arc::new(PromptState {
            text: text.to_string(),
            include_cwd,
            fail_invalidate,
            seen: Mutex::new(None),
            invalidated: Mutex::new(Vec::new()),
            sections: Mutex::new(Vec::new()),
        }))
    }

    pub fn seen(&self) -> Option<PromptOpts> {
        self.0.seen.lock().unwrap().clone()
    }

    pub fn invalidated(&self) -> Vec<SessionId> {
        self.0.invalidated.lock().unwrap().clone()
    }

    /// 已注册段落的段落名（按注册顺序）。
    pub fn registered_sections(&self) -> Vec<String> {
        self.0
            .sections
            .lock()
            .unwrap()
            .iter()
            .map(|section| section.name.clone())
            .collect()
    }
}

impl ContextPromptApi for FakePrompt {
    fn get_system_prompt<'a>(
        &'a self,
        _session_id: &'a SessionId,
        opts: PromptOpts,
    ) -> BoxFuture<'a, Result<Vec<String>, PromptError>> {
        *self.0.seen.lock().unwrap() = Some(opts.clone());
        let mut sections = vec![self.0.text.clone()];
        if self.0.include_cwd
            && let Some(cwd) = &opts.cwd
        {
            sections.push(format!("CWD:{cwd}"));
        }
        // 已注册段落按注册顺序求值：真实实现按 priority 排序，测试替身只关心段落文本。
        sections.extend(
            self.0
                .sections
                .lock()
                .unwrap()
                .iter()
                .map(|section| (section.get_prompt)(&opts))
                .filter(|text| !text.is_empty()),
        );
        Box::pin(async move { Ok(sections) })
    }

    fn register_post_system_prompt_hook(
        &self,
        _hook: PostSystemPromptHook,
    ) -> Result<HookHandle, PromptError> {
        Ok(HookHandle { id: 1 })
    }

    fn unregister_post_system_prompt_hook(&self, _handle: HookHandle) -> Result<(), PromptError> {
        Ok(())
    }

    fn register_section(&self, section: PromptSection) -> Result<PromptSectionHandle, PromptError> {
        let mut sections = self.0.sections.lock().unwrap();
        sections.push(section);
        Ok(PromptSectionHandle {
            id: sections.len() as u64,
        })
    }

    fn unregister_section(&self, _handle: PromptSectionHandle) -> Result<(), PromptError> {
        Ok(())
    }

    fn register_system_prompt_template(&self, _template: String) -> Result<(), PromptError> {
        Ok(())
    }

    fn invalidate_sections(&self, session_id: &SessionId) -> Result<(), PromptError> {
        self.0.invalidated.lock().unwrap().push(session_id.clone());
        if self.0.fail_invalidate {
            return Err(PromptError::BuildFailed("invalidate failed".into()));
        }
        Ok(())
    }
}

/// 把假提示词服务发布为当前代次的 `ContextPromptService`。
pub struct FakePromptPlugin;

impl Plugin for FakePromptPlugin {
    type Config = FakePrompt;
    type Input = FakePrompt;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ContextPromptService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        prompt: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(ContextPromptService {
            api: Box::new(prompt.clone()),
        }))?;
        Ok(())
    }
}
