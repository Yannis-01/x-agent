//! 原生审批操作者读取脱敏的续期候选，不提交续期。

use super::{ApprovalOperator, ClientError, REQUEST_TIMEOUT, runtime_id};
use crate::client::encode;
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const PATH: &str = "/api/v1/approvals/renewal-candidates";
const CANDIDATE_WINDOW: usize = 16;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRenewalCandidate {
    pub approval_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub turn_state_version: i64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRenewalPage {
    pub candidates: Vec<ApprovalRenewalCandidate>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub next_after: Option<String>,
}

impl ApprovalOperator {
    /// 读取可供核对的候选。原审批标识和暂停版本仍须经显式续期命令提交。
    pub async fn renewal_candidates(
        &self,
        after: Option<&str>,
    ) -> Result<ApprovalRenewalPage, ClientError> {
        if after.is_some_and(|value| !valid_identity(value)) {
            return Err(ClientError::Protocol("invalid renewal candidate cursor"));
        }
        let path = after.map_or_else(
            || PATH.to_owned(),
            |value| format!("{PATH}?after={}", encode(value)),
        );
        let page: ApprovalRenewalPage = self
            .0
            .json_with_status(
                Method::GET,
                &path,
                None,
                REQUEST_TIMEOUT,
                Some(StatusCode::OK),
            )
            .await?;

        let mut position = after.unwrap_or_default();
        let mut approvals = BTreeSet::new();
        if page.candidates.len() > CANDIDATE_WINDOW {
            return Err(ClientError::Protocol(
                "renewal candidate page exceeded its limit",
            ));
        }
        for candidate in &page.candidates {
            let approval_id = runtime_id(&candidate.approval_id)?;
            let turn_id = candidate.turn_id.as_str();
            if !valid_identity(&candidate.session_id)
                || !valid_identity(turn_id)
                || turn_id <= position
                || candidate.turn_state_version <= 0
                || !approvals.insert(approval_id)
            {
                return Err(ClientError::Protocol(
                    "invalid renewal candidate identity or order",
                ));
            }
            position = turn_id;
        }
        // 游标按实际扫描位置推进。全被过滤的页面仍允许有效续页。
        if page.next_after.as_deref().is_some_and(|next| {
            !valid_identity(next) || next <= after.unwrap_or_default() || next < position
        }) {
            return Err(ClientError::Protocol(
                "invalid renewal candidate continuation",
            ));
        }
        Ok(page)
    }
}

fn valid_identity(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}
