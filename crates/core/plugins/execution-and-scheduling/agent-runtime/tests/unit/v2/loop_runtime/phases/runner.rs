use super::*;

#[test]
fn skip_diagnostics_keep_the_cause_but_not_the_hook_payload() {
    let detail = "prompt=private /home/example/tool-output";
    let requested = SkipReason::Stopped(StopReason::Requested(detail.into()));
    assert_eq!(skip_label(&requested), "Stopped(Requested)");
    assert_eq!(
        skip_label(&SkipReason::Stopped(StopReason::MaxToolCalls)),
        "Stopped(MaxToolCalls)"
    );
    assert_eq!(
        skip_label(&SkipReason::PriorError(LoopErrorReason::BeforeHook)),
        "PriorError(BeforeHook)"
    );
    assert_eq!(skip_label(&SkipReason::Cancelled), "Cancelled");
}
