//! 浜旀潯鍥㈤槦 REST 璺敱锛氬垪琛ㄣ€佹ā寮忔壒閲忓垏鎹€佹垚鍛樺叧闂?缁堟涓庢秷鎭姇閫掋€?
//!
//! 澶勭悊鍣ㄥ彧鍋氫笁浠朵簨锛氳В鍑哄涓婚壌鍒嚭鐨勮皟鐢ㄨ€呰韩浠姐€佹妸浼犺緭 DTO 缈绘垚棰嗗煙璇锋眰銆佹妸棰嗗煙缁撴灉缈诲洖
//! 浼犺緭 DTO銆傚綊灞炴牎楠屻€佸箓绛変笌鐘舵€佽縼绉婚兘鍦ㄧ鍙ｅ唴閮紙[`crate::team::AgentTeam`] 鐨勫疄鐜帮級锛?
//! 澶勭悊鍣ㄤ笉澶嶅埗杩欎簺瑙勫垯銆?

use std::sync::Arc;

use agent_coordination_contracts::subagent::CallerContext;
use agent_coordination_contracts::team::{
    MemberModeChange, SendMessageRequest, SetMemberModesRequest, TeamSummary,
};
use axum::Json;
use axum::body::Body;
use axum::extract::{Extension, Path};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use context_management_contracts::context::PermissionMode;
use context_management_contracts::permission_mode_name;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::responses::team as wire;
use serde::Deserialize;

use super::{
    Generation, authenticated, coordination_error, error_response, internal, permission_denied,
    read_json, scoped_principal, validation,
};

/// 鎴愬憳璺緞鍙傛暟锛歚{team_name}/members/{member_name}`銆?
///
/// 妯℃澘娈电敤 `snake_case`锛堜笌鏃㈡湁鎻掍欢璺敱涓€鑷达級锛岃€?`core-wire` 鐨勮矾寰?DTO 鎶婂瓧娈甸噸鍛藉悕鎴?
/// `teamName`/`memberName`锛屼袱鑰呬笉鍖归厤锛屽洜姝ゅ湪鎻掍欢鍐呮湰鍦拌В鏋勩€?
#[derive(Debug, Deserialize)]
pub struct MemberPath {
    /// 鐩爣鍥㈤槦鍚嶃€?
    pub team_name: String,
    /// 鐩爣鎴愬憳鍚嶃€?
    pub member_name: String,
}

/// `team.list`锛氬垪鍑哄洟闃熸憳瑕併€?
///
/// 涓嶅彇鏌ヨ鍙傛暟锛氫綔鐢ㄥ煙瀹屽叏鐢辫韩浠藉喅瀹氣€斺€擿Launcher` 寰楀埌鍏ㄩ泦锛宍Device` 琚嫆锛?03锛夛紝
/// 鍥犱负璁惧韬唤鐪嬪埆鐨勭敤鎴风殑鍥㈤槦灞炰簬浣滅敤鍩熻繃瀹姐€?
/// 鍝嶅簲鏄?*瑁告暟缁?*锛堜笉鏄?`{ teams: [...] }`锛夛紝璁℃暟鏄暟瀛楋紝`memberCount` 涓嶅惈 leader銆?
pub async fn list_teams(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
) -> Response {
    let Some(generation) = generation else {
        return error_response(super::unavailable());
    };
    let principal = match authenticated(principal) {
        Ok(principal) => principal,
        Err(error) => return error_response(error),
    };
    if let Err(error) = scoped_scope(&principal) {
        return error_response(error);
    }

    match generation.services().team.list_teams(None).await {
        Ok(summaries) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(
                summaries
                    .into_iter()
                    .map(summary)
                    .collect::<Vec<wire::TeamSummary>>(),
            ),
        )
            .into_response(),
        Err(error) => error_response(coordination_error(error)),
    }
}

/// `team.set_member_modes`锛氭壒閲忓垏鎹㈡垚鍛樻潈闄愭ā寮忥紙鍏ㄦ湁鎴栧叏鏃狅級銆?
pub async fn set_member_modes(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    path: Path<String>,
    body: Body,
) -> Response {
    let Some(generation) = generation else {
        return error_response(super::unavailable());
    };
    if let Err(error) = scoped_principal(principal) {
        return error_response(error);
    }
    let body = match read_json::<core_wire::requests::team::TeamSetMemberModesBody>(body).await {
        Ok(body) => body,
        Err(error) => return error_response(error),
    };
    let team_name = path.0;
    let caller = match leader_caller(&generation, &team_name).await {
        Ok(caller) => caller,
        Err(error) => return error_response(error),
    };
    let request = SetMemberModesRequest {
        team_name,
        changes: body
            .changes
            .into_iter()
            .map(|change| MemberModeChange {
                member_name: change.member_name,
                // 棰嗗煙灞傛寜 `context-management-contracts` 鐨勮鑼冨悕锛坈amelCase锛夋瘮瀵规ā寮忥紝鍥犳
                // 杩欓噷缁忓绾︾殑鏄犲皠鍑芥暟鍙栧€硷紝涓嶆墜鍐欑浜屼唤瀛楅潰閲忋€?
                mode: permission_mode_name(permission_mode(change.mode)).to_owned(),
            })
            .collect(),
    };

    match generation
        .services()
        .team
        .set_member_modes(&caller, request)
        .await
    {
        Ok(result) => Json(wire::TeamSetMemberModeResponse {
            success: result.success,
            team_name: result.team_name,
            updated_count: f64::from(result.updated_count),
            changes: result
                .changes
                .into_iter()
                .map(|change| wire::TeamSetMemberModeResponseChangesItem {
                    member_name: change.member_name,
                    mode: change.mode,
                })
                .collect(),
        })
        .into_response(),
        Err(error) => error_response(coordination_error(error)),
    }
}

/// `team.member.shutdown`锛氳姹備竴涓垚鍛樺崗鍟嗗叧闂€?
pub async fn shutdown_member(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    path: Path<MemberPath>,
) -> Response {
    let Some(generation) = generation else {
        return error_response(super::unavailable());
    };
    if let Err(error) = scoped_principal(principal) {
        return error_response(error);
    }
    let MemberPath {
        team_name,
        member_name,
    } = path.0;
    let caller = match leader_caller(&generation, &team_name).await {
        Ok(caller) => caller,
        Err(error) => return error_response(error),
    };

    match generation
        .services()
        .team
        .shutdown_member(&caller, &team_name, &member_name)
        .await
    {
        Ok(result) => Json(wire::TeamMemberShutdownResponse {
            team_name: result.team_name,
            member_name: result.member_name,
            status: member_status_name(result.status).to_owned(),
        })
        .into_response(),
        Err(error) => error_response(coordination_error(error)),
    }
}

/// `team.member.terminate`锛氬己鍒剁粓姝竴涓垚鍛樸€?
pub async fn terminate_member(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    path: Path<MemberPath>,
) -> Response {
    let Some(generation) = generation else {
        return error_response(super::unavailable());
    };
    if let Err(error) = scoped_principal(principal) {
        return error_response(error);
    }
    let MemberPath {
        team_name,
        member_name,
    } = path.0;
    let caller = match leader_caller(&generation, &team_name).await {
        Ok(caller) => caller,
        Err(error) => return error_response(error),
    };

    match generation
        .services()
        .team
        .terminate_member(&caller, &team_name, &member_name)
        .await
    {
        Ok(result) => Json(wire::TeamMemberTerminateResponse {
            team_name: result.team_name,
            member_name: result.member_name,
            status: member_status_name(result.status).to_owned(),
        })
        .into_response(),
        Err(error) => error_response(coordination_error(error)),
    }
}

/// `team.sendMessage`锛氱粰鍥㈤槦閲岀殑涓€涓垚鍛樻姇閫掍竴鏉℃秷鎭€?
///
/// 褰掑睘鏍￠獙鍦ㄧ鍙ｉ噷锛?鍙湁鏈洟闃熺殑 leader 鎴栨垚鍛樺彲浠ユ姇閫?锛夛紝澶勭悊鍣ㄧ敤
/// [`leader_caller`] 閾搁€犲涓讳晶璋冪敤鏂广€?
pub async fn send_message(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    path: Path<String>,
    body: Body,
) -> Response {
    let Some(generation) = generation else {
        return error_response(super::unavailable());
    };
    if let Err(error) = scoped_principal(principal) {
        return error_response(error);
    }
    let body = match read_json::<core_wire::requests::team::TeamMessageRequest>(body).await {
        Ok(body) => body,
        Err(error) => return error_response(error),
    };
    let team_name = path.0;
    let caller = match leader_caller(&generation, &team_name).await {
        Ok(caller) => caller,
        Err(error) => return error_response(error),
    };
    let request = SendMessageRequest {
        team_name,
        recipient_name: body.recipient_name,
        message: body.message,
        sender_name: body.sender_name,
        caller,
    };

    match generation.services().team.send_message(request).await {
        Ok(result) => Json(wire::TeamMessageResponse {
            success: core_wire::LiteralBool::<true>,
            recipient_name: result.recipient_name,
        })
        .into_response(),
        Err(error) => error_response(coordination_error(error)),
    }
}

/// 浠庡洟闃熸。妗堥摳閫?*瀹夸富渚?*鐨勮皟鐢ㄦ柟涓婁笅鏂囷紙leader 浼氳瘽 + leader 浠ｇ悊鏍囪瘑锛夈€?
///
/// 鍥涙潯闇€瑕佽皟鐢ㄦ柟韬唤鐨勮矾鐢遍兘鐢ㄥ畠锛氱鍙ｇ殑褰掑睘鏍￠獙鍙"鏈洟闃熺殑 leader 浼氳瘽"锛堟姇閫掕繕鎺ュ彈鏈洟闃?
/// 鎴愬憳锛屼絾瀹夸富涓嶆寔鏈夋垚鍛樿韩浠斤級锛岃€?HTTP 澶勭悊鍣ㄦ墜閲屽彧鏈夊涓婚壌鍒嚭鐨勪汉绫昏韩浠斤紙鍚姩鍣ㄦ垨璁惧锛夛紝鎷夸笉鍒?
/// 鍥㈤槦韬唤銆傝繖閲?*涓?*浼€犱竴涓┖ `CallerContext`鈥斺€旈偅浼氱粫杩囧綊灞炴牎楠岋紝璁╀换浣曚細璇濋兘鑳芥敼鍒汉鐨?
/// 鍥㈤槦鈥斺€旇€屾槸浠庢。妗堝弽鏌?leader锛氬涓讳腑闂翠欢宸茬粡瀹屾垚浜虹被閴存潈锛孯EST 鏄涓荤殑鍙俊鍏ュ彛锛屽畠浠ｈ〃鐨?
/// 灏辨槸"杩欐敮鍥㈤槦鐨?leader 浼氳瘽"銆傚洟闃熶笉瀛樺湪鏃舵。妗堣鍙栧け璐ワ紙鎸?404 杩斿洖锛夛紱鏃ф。妗堢己
/// `leader_session` 鏃惰繑鍥?500锛堟病鏈夊彲閾搁€犵殑韬唤锛屼篃涓嶈兘鐚滀竴涓級銆?
///
/// # 鍥㈤槦鍚嶅厛鏍￠獙
///
/// 鍥㈤槦鍚嶄細鎷艰繘妗ｆ璺緞锛岃€岃矾寰勫眰鍦ㄥ彂甯冩瀯寤洪噷涓嶆嫆缁?`..` 涓庡垎闅旂锛堝彧鏈夋暣鐩綍鍒犻櫎渚嬪锛岃
/// [`crate::team::TeamPaths`] 鐨勬ā鍧楁枃妗ｏ級銆傚鐞嗗櫒**蹇呴』鍏?*鐢ㄥ崗璋冨櫒鍚屼竴涓牎楠屾嫆缁濋潪娉曞悕瀛楋紝
/// 鍐嶇妗ｆ锛氬惁鍒?`PUT /api/v2/team/%2E%2E%2F鈥?鈥 杩欑被璇锋眰浼氬幓璇?`teams` 鏍圭洰褰曚箣澶栫殑
/// `team.json`锛堝彂甯冩瀯寤洪噷鍙樻垚瀛樺湪鎬?瑙ｆ瀽鎺㈡祴锛屽紑鍙戞瀯寤洪噷鍒欑偢鍦?`team_dir` 鐨勬柇瑷€涓婏級銆?
/// 瀵硅皟鐢ㄦ柟鑰岃█杩欐槸鍏ュ弬閿欒锛屾墍浠ョ炕璇戞垚 400 `validation`锛堢鍙ｅ眰鍚屾牱鐨勫け璐ユ槸 `Internal`锛?
/// 鍥犱负濂戠害娌℃湁鍏ュ弬閿欒鍙樹綋锛夈€?
async fn leader_caller(
    generation: &Generation,
    team_name: &str,
) -> Result<CallerContext, core_wire::ErrorResponse> {
    crate::team::validate_team_name(team_name)
        .map_err(|_| validation(crate::team::INVALID_TEAM_NAME))?;
    let manifest = generation
        .services()
        .archive
        .load(team_name)
        .await
        .map_err(coordination_error)?;
    let Some(session_id) = manifest.leader_session else {
        return Err(internal("the team archive has no leader session"));
    };
    Ok(CallerContext {
        session_id,
        agent_id: manifest.leader_id,
        // 浠ｇ悊绫诲瀷鍙敤浜庢淳鍙戦摼璺殑瀹氫箟瑙ｆ瀽锛屽洟闃熸搷浣滀笉鐪嬪畠銆?
        agent_type: None,
    })
}

/// `GET /api/v2/team` 鐨勮韩浠戒綔鐢ㄥ煙锛歚Device` 韬唤涓€寰嬫嫆缁濄€?
///
/// 璇ヨ矾鐢变笉鎺ュ彈浼氳瘽鏌ヨ鍙傛暟锛屾彃浠舵病鏈夎瘉鎹妸璁惧韬唤鏀剁獎鍒板畠鑷繁鐢ㄦ埛鐨勪細璇濓紱
/// 鑰?鍝簺浼氳瘽灞炰簬杩欎釜鐢ㄦ埛"涓嶅湪鏈彃浠剁殑鏈嶅姟闈㈤噷锛屽涓讳腑闂翠欢鎵嶆槸鏉冨▉銆?
fn scoped_scope(principal: &RequestPrincipal) -> Result<(), core_wire::ErrorResponse> {
    match principal {
        RequestPrincipal::Device { .. } => {
            Err(permission_denied("a device request cannot list every team"))
        }
        RequestPrincipal::Launcher => Ok(()),
    }
}

/// 棰嗗煙鎽樿 鈫?浼犺緭鎽樿锛堣鏁版槸鏁板瓧锛宍memberCount` 涓嶅惈 leader锛夈€?
fn summary(summary: TeamSummary) -> wire::TeamSummary {
    wire::TeamSummary {
        name: summary.name,
        member_count: f64::from(summary.member_count),
        running_count: f64::from(summary.running_count),
        idle_count: f64::from(summary.idle_count),
    }
}

/// 鎴愬憳鎿嶄綔鍚庣殑鐘舵€佸悕锛氫笌 `core-wire` 鐨?`status` 瀛楃涓插悓涓€鍙栧€硷紙`snake_case`锛夈€?
fn member_status_name(
    status: agent_coordination_contracts::team::MemberOperationStatus,
) -> &'static str {
    use agent_coordination_contracts::team::MemberOperationStatus;
    match status {
        MemberOperationStatus::Running => "running",
        MemberOperationStatus::Idle => "idle",
        MemberOperationStatus::ShutdownRequested => "shutdown_requested",
        MemberOperationStatus::Terminated => "terminated",
    }
}

/// 浼犺緭灞傜殑妯″紡鍚?鈫?浼氳瘽濂戠害鐨勬潈闄愭ā寮忋€?
///
/// 涓や釜鏋氫妇鐨勫彇鍊间竴涓€瀵瑰簲锛坄core-wire` 鐨?`changes[].mode` 涓?`PermissionMode` 閮芥槸鍚屼竴缁?
/// camelCase 鍚嶇О锛夛紱涓嶈璇嗙殑鍙栧€间笉浼氬嚭鐜板湪杩欓噷鈥斺€斿弽搴忓垪鍖栧凡缁忔寜鏋氫妇鎷掔粷杩囦簡銆?
fn permission_mode(
    mode: core_wire::requests::team::TeamSetMemberModesBodyChangesItemMode,
) -> PermissionMode {
    use core_wire::requests::team::TeamSetMemberModesBodyChangesItemMode as Wire;
    match mode {
        Wire::AcceptEdits => PermissionMode::AcceptEdits,
        Wire::BypassPermissions => PermissionMode::BypassPermissions,
        Wire::Default => PermissionMode::Default,
        Wire::DontAsk => PermissionMode::DontAsk,
        Wire::Plan => PermissionMode::Plan,
        Wire::Auto => PermissionMode::Auto,
    }
}
