use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::find::FindFilesQuery;
use core_wire::responses::find::FindFilesResponse200;

pub const FIND_FILES: SdkContract = SdkContract::v1("find.files")
    .get("/find/file")
    .public()
    .auth(Auth::scope("search:read"))
    .query::<FindFilesQuery>()
    .tags(&["find"])
    .summary("Find files")
    .description("在指定工作目录下按文件名模糊匹配查找文件，返回匹配到的文件路径字符串数组。")
    .returns(Response::json_schema(
        200,
        "SearchFilePathArray",
        "File search matches",
        Schema::for_alias::<FindFilesResponse200, _>(
            core_wire::responses::find::SearchFilePathArraySchema,
        ),
    ));
