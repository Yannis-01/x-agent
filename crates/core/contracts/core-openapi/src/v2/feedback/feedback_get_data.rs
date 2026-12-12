use crate::{Auth, Response, SdkContract};
use core_wire::requests::feedback::FeedbackGetDataQuery;
use core_wire::responses::feedback::FeedbackGetDataResponse200;

/// `GET /feedback` — Get feedback data for client (env info + log zip + URL constants).
pub const FEEDBACK_GET_DATA: SdkContract = SdkContract::v2("feedback.getData")
    .get("/feedback")
    .internal()
    .auth(Auth::scope("feedback:read"))
    .query::<FeedbackGetDataQuery>()
    .tags(&["feedback"])
    .summary("Get feedback data for client (env info + log zip + URL constants)")
    .description("Returns all server-side data the client needs to handle 12345 feedback: environment info, log zip, and feedback URL constants.")
    .returns(Response::json::<FeedbackGetDataResponse200>(200, "FeedbackResponse", "Feedback data for client (or in-stream error body with stream_error=true)"));
