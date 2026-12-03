//! Skills, prompt commands and the slash-command registry.
//!
//! Paths and shapes follow the OpenAPI contracts in `core-openapi`
//! (singular resource; the asset id travels in the query or body).

use super::{Client, ClientError, encode};
pub use core_wire::responses::command::CommandInfo;
pub use extension_management_contracts::extensions::{
    CommandAllResponse, CommandRemoveResponse, SkillDetail, SlashCommandExecuteBody,
    SlashCommandExecuteResponse, SlashCommandInfo,
};
pub use extension_management_contracts::requests::skill::{
    SkillDisableRequest, SkillEnableRequest, SkillEnableRequestState, SkillRemoveRequest,
    SkillValidateRequest,
};
pub use extension_management_contracts::responses::skill::{
    SkillDisableResponse, SkillEnableResponse, SkillExistsResponse, SkillInfo, SkillRemoveResponse,
    SkillValidateResponse,
};
use http::Method;
use serde_json::json;

impl Client {
    pub async fn list_slash_commands(&self) -> Result<Vec<SlashCommandInfo>, ClientError> {
        self.transport
            .json(Method::GET, "/api/v1/slash-command", None)
            .await
    }

    /// Run a `/name args` line. A `submit` result answers 202 with the turn id.
    pub async fn execute_slash_command(
        &self,
        line: &str,
        session_id: Option<&str>,
    ) -> Result<SlashCommandExecuteResponse, ClientError> {
        let body = SlashCommandExecuteBody {
            line: line.to_owned(),
            session_id: session_id.map(str::to_owned),
        };
        self.transport
            .json(
                Method::POST,
                "/api/v1/slash-command/execute",
                Some(json!(body)),
            )
            .await
    }

    pub async fn list_skills(&self) -> Result<Vec<SkillInfo>, ClientError> {
        self.transport
            .json(Method::GET, "/api/v1/skill", None)
            .await
    }

    pub async fn skill_exists(&self, id: &str) -> Result<SkillExistsResponse, ClientError> {
        self.transport
            .json(
                Method::GET,
                &format!("/api/v1/skill/exists?id={}", encode(id)),
                None,
            )
            .await
    }

    pub async fn skill_detail(&self, id: &str) -> Result<SkillDetail, ClientError> {
        self.transport
            .json(
                Method::GET,
                &format!("/api/v1/skill/detail?id={}", encode(id)),
                None,
            )
            .await
    }

    /// `state` is `"name-only"` or `"user-only"`; `None` restores `"on"`.
    pub async fn enable_skill(
        &self,
        id: &str,
        state: Option<&str>,
    ) -> Result<SkillEnableResponse, ClientError> {
        let body = SkillEnableRequest {
            id: id.to_owned(),
            state: state.map(|s| match s {
                "name-only" => SkillEnableRequestState::NameOnly,
                _ => SkillEnableRequestState::UserOnly,
            }),
            directory: None,
            workspace: None,
            additional_properties: Default::default(),
        };
        self.transport
            .json(Method::POST, "/api/v1/skill/enable", Some(json!(body)))
            .await
    }

    pub async fn disable_skill(&self, id: &str) -> Result<SkillDisableResponse, ClientError> {
        let body = SkillDisableRequest {
            id: id.to_owned(),
            directory: None,
            workspace: None,
            additional_properties: Default::default(),
        };
        self.transport
            .json(Method::POST, "/api/v1/skill/disable", Some(json!(body)))
            .await
    }

    pub async fn delete_skill(&self, id: &str) -> Result<SkillRemoveResponse, ClientError> {
        let body = SkillRemoveRequest {
            id: id.to_owned(),
            scope: None,
            directory: None,
            workspace: None,
            additional_properties: Default::default(),
        };
        self.transport
            .json(Method::DELETE, "/api/v1/skill", Some(json!(body)))
            .await
    }

    pub async fn validate_skill(
        &self,
        file_path: &str,
    ) -> Result<SkillValidateResponse, ClientError> {
        let body = SkillValidateRequest {
            file_path: file_path.to_owned(),
            additional_properties: Default::default(),
        };
        self.transport
            .json(Method::POST, "/api/v1/skill/validate", Some(json!(body)))
            .await
    }

    pub async fn list_commands(&self) -> Result<Vec<CommandInfo>, ClientError> {
        self.transport
            .json(Method::GET, "/api/v1/command", None)
            .await
    }

    pub async fn list_all_commands(&self) -> Result<CommandAllResponse, ClientError> {
        self.transport
            .json(Method::GET, "/api/v1/command/all", None)
            .await
    }

    pub async fn command_detail(&self, name: &str) -> Result<CommandInfo, ClientError> {
        self.transport
            .json(
                Method::GET,
                &format!("/api/v1/command/{}", encode(name)),
                None,
            )
            .await
    }

    pub async fn delete_command(&self, name: &str) -> Result<CommandRemoveResponse, ClientError> {
        self.transport
            .json(
                Method::DELETE,
                &format!("/api/v1/command/{}", encode(name)),
                None,
            )
            .await
    }
}
