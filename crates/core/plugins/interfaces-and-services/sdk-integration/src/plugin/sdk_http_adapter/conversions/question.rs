// 问答接口转换示例。如需启用，取消下方注释，并在 conversions::routes() 中调用 question::register(&mut routes)。
/*
use super::super::{ForwardRoute, json};
use agent_plugin_http::{Method, Path, Query};
use core_wire::{
    requests::question::{
        QuestionListQuery, QuestionRejectPath, QuestionRejectQuery, QuestionReplyBody,
        QuestionReplyPath, QuestionReplyQuery,
    },
    responses::question::{
        QuestionListResponse200, QuestionRejectResponse200, QuestionReplyResponse200,
    },
};
use serde::{Deserialize, Serialize};

pub(super) fn register(routes: &mut Vec<ForwardRoute>) {
    routes.extend([list(), reject(), reply()]);
}

fn list() -> ForwardRoute {
    let mut route = ForwardRoute::alias(
        Method::GET,
        "/api/v2/question",
        Method::GET,
        "/internal/questions/pending",
    );
    route.request = Some(|req| json::request_from(req, list_to_plugin));
    route.response = Some(|res| Box::pin(json::sdk_item_list(res, list_to_sdk)));
    route
}

fn list_to_plugin(Query(query): Query<QuestionListQuery>) -> json::TargetRequest<impl Serialize> {
    json::TargetRequest::empty().query([("scope", query.workspace), ("directory", query.directory)])
}

#[derive(Deserialize)]
struct PendingQuestions {
    pending: QuestionListResponse200,
}

fn list_to_sdk(result: PendingQuestions) -> QuestionListResponse200 {
    result.pending
}

pub fn reject_by_id_example() -> ForwardRoute {
    let mut route = ForwardRoute::alias(
        Method::POST,
        "/examples/question/{requestID}/reject",
        Method::DELETE,
        "/internal/questions/{ticket}",
    );
    route.request = Some(|req| json::request_from(req, reject_by_id_to_plugin));
    route.response = Some(|res| json::sdk_json_ok(res, reject_to_sdk, Some(true)));
    route
}

fn reject_by_id_to_plugin(Path(path): Path<QuestionRejectPath>) -> json::TargetRequest {
    json::TargetRequest::empty().path("ticket", path.request_id)
}

fn reject() -> ForwardRoute {
    let mut route = ForwardRoute::alias(
        Method::POST,
        "/api/v2/question/{requestID}/reject",
        Method::DELETE,
        "/internal/questions/{ticket}",
    );
    route.request = Some(|req| json::request_from(req, reject_to_plugin));
    route.response = Some(|res| json::sdk_json_ok(res, reject_to_sdk, Some(true)));
    route
}

fn reject_to_plugin(
    (Path(path), Query(query)): (Path<QuestionRejectPath>, Query<QuestionRejectQuery>),
) -> json::TargetRequest<impl Serialize> {
    json::TargetRequest::empty()
        .path("ticket", path.request_id)
        .query([("scope", query.workspace), ("directory", query.directory)])
}

#[derive(Deserialize)]
struct RejectionResult {
    rejected: QuestionRejectResponse200,
}

fn reject_to_sdk(result: RejectionResult) -> QuestionRejectResponse200 {
    result.rejected
}

fn reply() -> ForwardRoute {
    let mut route = ForwardRoute::alias(
        Method::POST,
        "/api/v2/question/{requestID}/reply",
        Method::PUT,
        "/internal/questions/{ticket}/answers",
    );
    route.request = Some(|request| json::request_to(request, reply_to_plugin));
    route.response = Some(|response| json::sdk_json_ok(response, reply_to_sdk, Some(true)));
    route
}

#[derive(Serialize)]
struct SubmitAnswers {
    directory: Option<String>,
    choices: Vec<Vec<String>>,
}

fn reply_to_plugin(
    path: QuestionReplyPath,
    query: QuestionReplyQuery,
    body: QuestionReplyBody,
) -> json::TargetRequest<impl Serialize, SubmitAnswers> {
    json::TargetRequest::empty()
        .path("ticket", path.request_id)
        .query([("scope", query.workspace)])
        .body(SubmitAnswers {
            directory: query.directory,
            choices: body.answers,
        })
}

#[derive(Deserialize)]
struct SubmissionResult {
    accepted: QuestionReplyResponse200,
}

fn reply_to_sdk(reply: SubmissionResult) -> QuestionReplyResponse200 {
    reply.accepted
}
*/
