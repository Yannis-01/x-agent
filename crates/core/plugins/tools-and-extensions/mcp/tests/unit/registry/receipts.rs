use super::*;
use serde_json::json;

#[test]
fn response_must_match_every_field_before_adopting_a_result() {
    let op = Operation {
        key: "k".into(),
        digest: "d".into(),
        authority: "billing".into(),
        tool: "increment".into(),
    };
    let mut reply = json!(op);
    reply["state"] = json!("completed");
    assert_eq!(decode(&op, reply.clone()), Outcome::Unknown);
    reply["output"] = json!("count=1");
    assert_eq!(
        decode(&op, reply.clone()),
        Outcome::Completed("count=1".into())
    );
    for field in ["authority", "digest", "key", "tool", "state", "extra"] {
        let mut wrong = reply.clone();
        wrong[field] = json!("other");
        assert_eq!(decode(&op, wrong), Outcome::Unknown, "{field}");
    }
    reply["output"] = json!("x".repeat(65537));
    assert_eq!(decode(&op, reply.clone()), Outcome::Unknown);
    reply["state"] = json!("not_executed");
    assert_eq!(decode(&op, reply.clone()), Outcome::Unknown);
    reply.as_object_mut().unwrap().remove("output");
    assert_eq!(decode(&op, reply), Outcome::NotExecuted);
}
