//! `session-prompt-history` 的 Cordis 适配入口：装配输入历史仓储并注册 v2 查询端点。
//!
//! 业务实现见 [`crate::prompt_history`]：只读写用户级 `history.jsonl`，不依赖会话服务与
//! Agent Runtime——历史按项目目录组织，未启动运行时的宿主也要能查询。
//!
//! 本插件不发布 Service 槽：Service 按仓库约定声明在契约层（CodeAgentContracts），
//! 归属不在本仓。`prepare` 产出的 [`PromptHistory`] 就是运行输入，进程内写入方通过
//! `PromptHistory::record` 追加历史；补上契约槽后再由本插件 `provide`。
//!
//! 依赖：`HttpServerService` 是必需的；端点随本插件的运行代次注册与撤销。

use crate::prompt_history::PromptHistory;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use core_runtime_services::http_server::HttpServerService;
use std::{convert::Infallible, io, path::PathBuf, sync::Arc};

/// 插件名：不发布服务，名字只用于标识与日志。
pub const PLUGIN_NAME: &str = "codeagent.session-prompt-history";

/// 插件配置：用户级配置根，输入历史落在其下的 `history.jsonl`。
#[derive(Clone, Debug)]
pub struct PromptHistoryConfig {
    /// 用户级配置根，与 `transcript`、技能、设置的目录同根。
    pub config_home: PathBuf,
}

/// `session-prompt-history` 的 Cordis 入口。
pub struct PromptHistoryPlugin;

impl Plugin for PromptHistoryPlugin {
    type Config = PromptHistoryConfig;
    type Input = Arc<PromptHistory>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::new(PromptHistory::new(config.config_home)))
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<HttpServerService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        history: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let http = context
            .service_snapshot::<HttpServerService>()
            .map_err(io::Error::other)?;
        let registrar = http.registrar_for(&context)?;
        crate::api::history::register(&context, &registrar, Arc::clone(history))
    }
}
