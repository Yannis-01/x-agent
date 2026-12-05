use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::feed::FeedListResponse200;

/// `GET /feed` — List feed items.
pub const FEED_LIST: Contract = Contract {
    id: "feed.list",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "FeedListResponse",
    method: "GET",
    path: "/feed",
    tags: &["feed"],
    summary: "List feed items",
    description: Some("查询新功能提示、紧急公告、版本禁用通知等 feed 项列表"),
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Feed 项列表",
        schema: Some(Schema::for_alias::<FeedListResponse200, _>(
            core_wire::responses::feed::FeedListResponseSchema,
        )),
    },
    capability: Capability {
        resource: "feed",
        action: "list",
    },
};
