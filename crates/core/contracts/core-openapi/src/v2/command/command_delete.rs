use crate::{Auth, Response, SdkContract};
use core_wire::requests::command::CommandDeletePath;
use core_wire::requests::command::CommandDeleteQuery;
use core_wire::responses::command::CommandDeleteResponse200;

/// `DELETE /command/{commandId}` — Delete command.
pub const COMMAND_DELETE: SdkContract = SdkContract::v2("command.delete")
    .delete("/command/{commandId}")
    .internal()
    .auth(Auth::scope("discovery:write"))
    .path_params::<CommandDeletePath>()
    .query::<CommandDeleteQuery>()
    .tags(&["command"])
    .summary("Delete command")
    .description("删除指定的自定义 slash command。支持用户级和项目级两种作用域。成功删除后清除缓存并标记为 disabled。")
    .returns(Response::json::<CommandDeleteResponse200>(200, "CommandDeleteResponse", "删除成功，返回被删除文件路径"));
