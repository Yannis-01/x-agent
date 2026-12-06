use super::*;

/// 三个槽位，依次放入“第一个、第二个、第三个”的结果。
fn filled_slots() -> ResultSlots<ToolResult> {
    let mut slots = ResultSlots::new(3);
    slots.put(0, ToolResult::Completed("first".into()));
    slots.put(1, ToolResult::Cancelled);
    slots.put(2, ToolResult::Failed("third".into()));
    slots
}

#[test]
fn ut_every_slot_filled_returns_results_in_call_order() {
    let results = collected(filled_slots());
    assert_eq!(
        results,
        [
            ToolResult::Completed("first".into()),
            ToolResult::Cancelled,
            ToolResult::Failed("third".into())
        ]
    );
}

#[test]
#[should_panic(expected = "every tool call writes a result")]
fn ut_a_slot_without_a_result_is_never_replaced_by_an_empty_list() {
    // 中间一个调用没有结果：取出时必须暴露出来，不能悄悄变成“本轮没有结果”。
    let mut slots = ResultSlots::new(3);
    slots.put(0, ToolResult::Completed("first".into()));
    slots.put(2, ToolResult::Failed("third".into()));
    let _ = collected(slots);
}
