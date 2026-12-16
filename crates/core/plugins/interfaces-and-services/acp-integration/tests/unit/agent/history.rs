use super::*;

#[test]
fn replay_reports_the_stored_tool_state() {
    for (status, expected) in [
        ("pending", "failed"),
        ("running", "in_progress"),
        ("stalled", "in_progress"),
        ("completed", "completed"),
        ("error", "failed"),
    ] {
        let part = json!({"type":"tool","tool":"Read","callID":"tool","state":{"status":status,"input":{},"error":"permission denied"}});
        let update = replay_tool(&part, "/project", false, false).unwrap();
        assert_eq!(update["status"], expected);
        assert_eq!(
            update["_meta"]["codeAgentCLI"]["stalled"]
                .as_bool()
                .unwrap_or(false),
            status == "stalled"
        );
        if status == "pending" {
            assert_eq!(update["toolCallId"], "tool");
            assert!(
                update["content"][0]["content"]["text"]
                    .as_str()
                    .unwrap()
                    .contains("cannot be resumed")
            );
            let live = replay_tool(&part, "/project", false, true).unwrap();
            assert_eq!(live["status"], "pending");
            assert!(live.get("content").is_none());
        }
        if status == "error" {
            assert!(
                update["content"][0]["content"]["text"]
                    .as_str()
                    .unwrap()
                    .contains("permission denied")
            );
        }
    }
}

#[test]
fn history_preserves_inline_images_without_reading_external_files() {
    assert_eq!(
        replay_image(&json!({"type":"file","mime":"image/png","url":"data:image/png;base64,YWJj"})),
        Some(json!({"type":"image","mimeType":"image/png","data":"YWJj"}))
    );
    for url in [
        "file:///example.png",
        "data:text/plain;base64,YWJj",
        "data:image/png;base64,",
    ] {
        assert!(replay_image(&json!({"url":url})).is_none());
    }
}

#[test]
fn history_reads_core_token_counts_and_omits_unknown_usage() {
    assert_eq!(
        replay_usage(
            &json!({"input":3,"output":2,"cacheRead":4,"cacheWrite":1}),
            12000
        ),
        Some(json!({"sessionUpdate":"usage_update","used":10,"size":12000}))
    );
    assert_eq!(
        replay_usage(&json!({"input_tokens":3,"output_tokens":2}), 8000).unwrap()["used"],
        5
    );
    assert!(replay_usage(&json!({}), 8000).is_none());
}
