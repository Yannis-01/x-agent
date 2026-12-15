use super::PlanProgress;
use serde_json::{Value, json};

fn create(id: &str) -> Value {
    json!({"task": {"id": id, "subject": "stage"}})
}

fn update(id: &str, from: &str, to: &str) -> Value {
    json!({"success": true, "taskId": id, "statusChange": {"from": from, "to": to}})
}

fn task_plan<const N: usize>(ids: [&str; N]) -> PlanProgress {
    let mut plan = PlanProgress::default();
    let created = ids.map(create);
    assert_eq!(
        plan.observe(created.iter().map(|v| ("TaskCreate", v))),
        None
    );
    plan
}

#[test]
fn counts_current_run_tasks_once_at_end_of_turn() {
    let mut plan = task_plan(["1", "2", "3", "4", "5"]);
    let start = update("1", "pending", "in_progress");
    assert_eq!(plan.observe([("TaskUpdate", &start)].into_iter()), None);
    let done = update("1", "in_progress", "completed");
    assert_eq!(
        plan.observe([("TaskUpdate", &done)].into_iter()),
        Some((1, 4))
    );
    assert_eq!(plan.observe([("TaskUpdate", &done)].into_iter()), None);
    assert_eq!(
        plan.observe(
            [
                ("TaskUpdate", &update("2", "pending", "completed")),
                ("TaskUpdate", &update("3", "pending", "completed")),
                ("TaskUpdate", &update("4", "pending", "in_progress")),
            ]
            .into_iter()
        ),
        Some((3, 2))
    );
}

#[test]
fn skips_old_tasks_failures_and_reverted_completions() {
    let mut plan = PlanProgress::default();
    let mut failed = update("1", "pending", "completed");
    failed["success"] = json!(false);
    assert_eq!(
        plan.observe(
            [
                (
                    "TaskList",
                    &json!({"tasks":[{"id":"old", "status":"pending"}]})
                ),
                ("TaskUpdate", &update("old", "pending", "completed")),
                ("TaskCreate", &create("1")),
                ("TaskCreate", &create("2")),
                ("TaskCreate", &create("3")),
                ("TaskCreate", &json!({"task":{}})),
                ("TaskUpdate", &failed),
                (
                    "TaskUpdate",
                    &json!({"success":true, "taskId":"1", "statusChange":null})
                ),
                ("TaskUpdate", &update("2", "pending", "completed")),
                ("TaskUpdate", &update("2", "completed", "pending")),
                ("TaskUpdate", &update("3", "pending", "deleted")),
            ]
            .into_iter()
        ),
        None
    );
    assert_eq!(
        plan.observe(
            [
                ("TaskCreate", &create("4")),
                ("TaskUpdate", &update("4", "pending", "completed")),
            ]
            .into_iter()
        ),
        Some((1, 2))
    );
}

#[test]
fn deleting_completed_tasks_keeps_their_contribution_but_reopening_does_not() {
    let mut plan = task_plan(["1", "2", "3", "4"]);
    let mut apply = |changes: &[Value]| plan.observe(changes.iter().map(|v| ("TaskUpdate", v)));
    assert_eq!(apply(&[update("1", "pending", "completed")]), Some((1, 3)));
    assert_eq!(
        apply(&[
            update("1", "completed", "deleted"),
            update("2", "pending", "completed"),
        ]),
        Some((2, 2))
    );
    assert_eq!(apply(&[update("2", "completed", "pending")]), None);
    assert_eq!(apply(&[update("3", "pending", "completed")]), Some((2, 2)));
}

#[test]
fn conflicting_updates_ignore_only_the_ambiguous_task_in_either_order() {
    let finish = update("1", "pending", "completed");
    let reopen = update("1", "completed", "pending");
    let other = update("2", "pending", "completed");
    for pair in [[&finish, &reopen], [&reopen, &finish]] {
        let mut plan = task_plan(["1", "2", "3"]);
        let mut apply =
            |changes: &[&Value]| plan.observe(changes.iter().map(|&v| ("TaskUpdate", v)));
        assert_eq!(apply(&pair), None);
        assert_eq!(apply(&[pair[0], pair[1], &other, &other]), Some((1, 2)));
        assert_eq!(apply(&[&finish]), Some((2, 1)));
    }
}

fn todo(name: &str, status: &str) -> Value {
    json!({"content":name, "activeForm":name, "status":status})
}

fn write(plan: &mut PlanProgress, old: &[&Value], new: &[&Value]) -> Option<(u32, u32)> {
    let result = json!({"oldTodos":old, "newTodos":new});
    plan.observe([("TodoWrite", &result)].into_iter())
}

#[test]
fn todo_reordering_addition_and_removal_do_not_fake_progress() {
    let mut plan = PlanProgress::default();
    let a = todo("A", "in_progress");
    let b = todo("B", "pending");
    let c = todo("C", "pending");
    let done = todo("A", "completed");
    assert_eq!(write(&mut plan, &[], &[&a, &b]), None);
    assert_eq!(write(&mut plan, &[&a, &b], &[&b, &a, &c]), None);
    assert_eq!(write(&mut plan, &[&b, &a, &c], &[&a, &c]), None);
    assert_eq!(write(&mut plan, &[&a, &c], &[&c, &done]), Some((1, 1)));
    assert_eq!(write(&mut plan, &[&a, &c], &[&c, &done]), None);
    let c_done = todo("C", "completed");
    assert_eq!(
        write(&mut plan, &[&c, &done], &[&c_done, &done]),
        Some((2, 0))
    );
}

#[test]
fn removing_a_completed_todo_preserves_progress_until_reopened() {
    let mut plan = PlanProgress::default();
    let a = todo("A", "pending");
    let b = todo("B", "pending");
    let c = todo("C", "pending");
    let da = todo("A", "completed");
    let db = todo("B", "completed");
    let dc = todo("C", "completed");
    assert_eq!(write(&mut plan, &[], &[&a, &b, &c]), None);
    assert_eq!(
        write(&mut plan, &[&a, &b, &c], &[&da, &b, &c]),
        Some((1, 2))
    );
    assert_eq!(write(&mut plan, &[&da, &b, &c], &[&db, &c]), Some((2, 1)));
    assert_eq!(write(&mut plan, &[&db, &c], &[&a, &db, &dc]), Some((2, 1)));
}

#[test]
fn parallel_checklist_replacements_do_not_guess_the_final_write() {
    let a = todo("A", "pending");
    let b = todo("B", "pending");
    let done = todo("A", "completed");
    let finish = json!({"oldTodos":[a,b],"newTodos":[done,b]});
    let reopen = json!({"oldTodos":[done,b],"newTodos":[a,b]});
    for pair in [[&finish, &reopen], [&reopen, &finish]] {
        let mut plan = PlanProgress::default();
        assert_eq!(write(&mut plan, &[], &[&a, &b]), None);
        assert_eq!(
            plan.observe(pair.into_iter().map(|v| ("TodoWrite", v))),
            None
        );
        assert_eq!(write(&mut plan, &[&a, &b], &[&done, &b]), Some((1, 1)));
    }
}

#[test]
fn todo_does_not_infer_completion_from_unknown_or_ambiguous_entries() {
    let mut plan = PlanProgress::default();
    let old = todo("old", "pending");
    let old_done = todo("old", "completed");
    let a = todo("A", "pending");
    let done = todo("A", "completed");
    assert_eq!(write(&mut plan, &[&old], &[&old_done, &a]), None);
    assert_eq!(write(&mut plan, &[&a], &[&a, &done]), None);
    assert_eq!(
        write(&mut plan, &[&a], &[&todo("renamed", "completed")]),
        None
    );
    assert_eq!(write(&mut plan, &[&a], &[&done]), None);
    assert_eq!(write(&mut plan, &[], &[&todo("broken", "invalid")]), None);
}
