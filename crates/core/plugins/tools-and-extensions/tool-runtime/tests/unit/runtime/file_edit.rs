use super::*;
use tool_execution_contracts::ToolFileEdit;

fn created(path: &str) -> ToolFileEdit {
    ToolFileEdit::Created { path: path.into() }
}

#[test]
fn an_empty_path_is_rejected_and_keeps_nothing() {
    let collector = FileEditCollector::default();

    assert_eq!(collector.accept(created("")), Some(false));

    assert!(collector.seal().is_empty());
}

#[test]
fn reports_are_kept_in_order_until_sealed() {
    let collector = FileEditCollector::default();
    assert_eq!(collector.accept(created("a.txt")), Some(true));
    assert_eq!(
        collector.accept(ToolFileEdit::Changed {
            path: "b.txt".into(),
        }),
        Some(true)
    );

    let sealed = collector.seal();

    assert_eq!(sealed.len(), 2);
    assert_eq!(sealed[0].path(), "a.txt");
    assert_eq!(sealed[1].path(), "b.txt");
    assert!(
        collector.seal().is_empty(),
        "sealing hands over the reports once"
    );
}

#[test]
fn a_report_after_the_result_is_sealed_is_refused() {
    let collector = FileEditCollector::default();
    collector.seal();

    assert_eq!(collector.accept(created("late.txt")), None);
}
