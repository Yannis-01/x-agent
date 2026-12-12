use crate::{Auth, Response, Schema, SdkContract};
use core_wire::responses::feed::FeedListResponse200;

/// `GET /feed` — List feed items.
pub const FEED_LIST: SdkContract = SdkContract::v2("feed.list")
    .get("/feed")
    .internal()
    .auth(Auth::scope("discovery:read"))
    .tags(&["feed"])
    .summary("List feed items")
    .description("查询新功能提示、紧急公告、版本禁用通知等 feed 项列表")
    .returns(Response::json_schema(
        200,
        "FeedListResponse",
        "Feed 项列表",
        Schema::for_alias::<FeedListResponse200, _>(
            core_wire::responses::feed::FeedListResponseSchema,
        ),
    ));
