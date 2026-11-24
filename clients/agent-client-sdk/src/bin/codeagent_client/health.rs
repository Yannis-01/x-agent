//! 服务级主动健康检查，按插件查看时只在本地筛选报告。

use super::{CliResult, print_json};
use agent_client_sdk::Client;
use serde_json::json;

pub(super) enum HealthCheck {
    Service,
    Plugin(String),
}

impl HealthCheck {
    pub(super) fn plugin(id: &str) -> CliResult<Self> {
        if id.len() > 256 || id.trim().is_empty() || id.chars().any(char::is_control) {
            return Err("无效的插件标识。".into());
        }
        Ok(Self::Plugin(id.to_owned()))
    }

    pub(super) async fn execute(self, client: &Client) -> CliResult<()> {
        if !client
            .capabilities()
            .features
            .iter()
            .any(|feature| feature == "manual_health_check")
        {
            return Err("服务未公布手动健康检查能力。".into());
        }
        // 接口只接受空命令。插件标识仅用于筛选一次完整检查的返回结果。
        let report = client.check_health().await?;
        let Self::Plugin(plugin_id) = self else {
            return print_json(&report);
        };
        let plugin = report
            .plugins
            .into_iter()
            .find(|item| item.plugin_id == plugin_id)
            .ok_or(if report.plugins_truncated {
                "健康报告的插件列表已截断，未返回指定插件。"
            } else {
                "健康报告未返回指定插件。"
            })?;
        print_json(&json!({
            "scope": "service",
            "plugin": plugin,
            "plugins_truncated": report.plugins_truncated,
        }))
    }
}
