use crate::{Auth, Response, SdkContract};
use core_wire::requests::model::ModelsWorkspaceQuery;
use core_wire::responses::model::ModelsWorkspaceResponse200;

/// `GET /model/workspace` — 获取工作空间模型拦截状态。
pub const MODELS_WORKSPACE: SdkContract = SdkContract::v2("models.workspace")
    .get("/model/workspace")
    .internal()
    .auth(Auth::public())
    .query::<ModelsWorkspaceQuery>()
    .tags(&["model"])
    .summary("获取工作空间模型拦截状态")
    .description("返回当前工作空间的 KIA 仓库状态和外部 AI 工具禁用状态，供 SDK/外部客户端判断。")
    .returns(Response::json::<ModelsWorkspaceResponse200>(
        200,
        "ModelsWorkspaceResponse",
        "工作空间模型拦截状态",
    ));
