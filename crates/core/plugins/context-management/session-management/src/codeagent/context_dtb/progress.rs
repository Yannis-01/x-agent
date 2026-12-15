//! 从本次 Run 内成功的工具结果识别阶段完成。Task 与 TodoWrite 是互斥的两套工具。
//! 只跟踪本次创建的任务，避免把同会话上一次请求留下的计划算进来。

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};

use serde_json::Value;

#[derive(Default, Debug)]
pub(super) struct PlanProgress {
    // 值为是否已完成。已用轮数按 Run 累计，清单移除已完成项时也保留其贡献。
    tasks: HashMap<String, bool>,
    todos: HashMap<u64, bool>,
    fingerprints: RandomState,
}

impl PlanProgress {
    /// 同一轮多个完成只触发一次重估。并行结果按调用顺序返回，无法据此推断写入顺序。
    pub(super) fn observe<'a>(
        &mut self,
        results: impl Iterator<Item = (&'a str, &'a Value)>,
    ) -> Option<(u32, u32)> {
        let mut updates = HashMap::new();
        let mut todo = None;
        for (tool, result) in results {
            match tool {
                "TaskCreate" => {
                    if let Some(id) = result["task"]["id"].as_str().filter(|id| !id.is_empty()) {
                        self.tasks.entry(id.to_owned()).or_insert(false);
                    }
                }
                "TaskUpdate" if result["success"] == true => {
                    let Some(id) = result["taskId"].as_str() else {
                        continue;
                    };
                    let change = &result["statusChange"];
                    if change["to"].is_string() {
                        // 相同结果去重。同一任务有冲突的状态变更时跳过该任务。
                        let prior = updates.entry(id).or_insert(Some(change));
                        if *prior != Some(change) {
                            *prior = None;
                        }
                    }
                }
                "TodoWrite" => {
                    // TodoWrite 整表替换，多次写入无法确定最终清单。
                    if todo.replace(result).is_some() {
                        return None;
                    }
                }
                _ => {}
            }
        }
        if let Some(result) = todo {
            return self.observe_todos(result);
        }
        let mut completed = false;
        for (id, change) in updates {
            let (Some(change), Some(done)) = (change, self.tasks.get_mut(id)) else {
                continue;
            };
            if change["to"] == "deleted" {
                if !*done {
                    self.tasks.remove(id);
                }
                continue;
            }
            if finished(&change["from"]) != Some(*done) {
                continue;
            }
            if let Some(next) = finished(&change["to"]) {
                completed |= next && !*done;
                *done = next;
            }
        }
        counts(&self.tasks, completed)
    }

    fn observe_todos(&mut self, result: &Value) -> Option<(u32, u32)> {
        let old = self.checklist(&result["oldTodos"])?;
        let next = self.checklist(&result["newTodos"])?;
        let mut completed = false;
        self.todos
            .retain(|key, done| *done || next.contains_key(key));
        for (key, done) in next {
            if let Some(previous) = self.todos.get_mut(&key) {
                completed |= done && !*previous && old.get(&key) == Some(&false);
                *previous = done;
            } else if !old.contains_key(&key) && !done {
                // 第一次见到时已存在于旧清单或已完成的条目不计入。
                self.todos.insert(key, false);
            }
        }
        counts(&self.todos, completed)
    }

    /// TodoWrite 没有稳定 ID。用内容的进程内指纹匹配，重排不影响身份。
    /// 有重复内容或无效状态时跳过整次写入，避免把条目误配。
    fn checklist(&self, value: &Value) -> Option<HashMap<u64, bool>> {
        let mut list = HashMap::new();
        for item in value.as_array()? {
            let text = item["content"].as_str()?.trim();
            let key = self.fingerprints.hash_one(text);
            if text.is_empty() || list.insert(key, finished(&item["status"])?).is_some() {
                return None;
            }
        }
        Some(list)
    }
}

fn finished(status: &Value) -> Option<bool> {
    match status.as_str()? {
        "pending" | "in_progress" => Some(false),
        "completed" => Some(true),
        _ => None,
    }
}

fn counts<K>(stages: &HashMap<K, bool>, newly_completed: bool) -> Option<(u32, u32)> {
    if !newly_completed {
        return None;
    }
    let total = u32::try_from(stages.len()).ok()?;
    let completed = stages.values().filter(|&&done| done).count() as u32;
    Some((completed, total - completed))
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_dtb/progress.rs"]
mod tests;
