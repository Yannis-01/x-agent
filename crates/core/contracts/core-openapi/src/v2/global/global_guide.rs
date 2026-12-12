use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::global::GlobalGuideBody;
use core_wire::responses::global::GlobalGuideResponse200;

/// `POST /global/guide` — Generate a guidance prompt for the user's question.
pub const GLOBAL_GUIDE: SdkContract = SdkContract::v2("global.guide")
    .post("/global/guide")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .body(Body::required_json::<GlobalGuideBody>("GuideRequest"))
    .tags(&["global"])
    .summary("Generate a guidance prompt for the user's question")
    .description("Constructs a guidance prompt based on the user's question, helping them formulate better instructions.")
    .returns(Response::json::<GlobalGuideResponse200>(200, "GuideResponse", "Guidance prompt result"));
