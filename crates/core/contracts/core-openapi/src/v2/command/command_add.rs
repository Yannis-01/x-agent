use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::command::CommandAddBody;
use core_wire::responses::command::CommandAddResponse200;

/// `POST /command/add` — Install command from AI Market.
pub const COMMAND_ADD: SdkContract = SdkContract::v2("command.add")
    .post("/command/add")
    .internal()
    .auth(Auth::scope("discovery:write"))
    .body(Body::required_json::<CommandAddBody>("CommandAddV2Request"))
    .tags(&["command"])
    .summary("Install command from AI Market")
    .description("从 AI Market 下载指定的 slash command 文件并保存到本地配置目录。服务端根据 scope 和 directory 自动计算目标安装目录。")
    .returns(Response::json::<CommandAddResponse200>(200, "CommandAddV2Response", "安装成功，返回文件路径和版本号"));
