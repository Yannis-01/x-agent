//! Service slot of the task list.

use crate::TaskList;
use cordis_plugin_sdk::Service;
use std::sync::Arc;

/// The Cordis service that publishes the task list of the running process.
pub struct TaskListService(pub Arc<dyn TaskList>);

impl Service for TaskListService {
    const NAME: &'static str = "codeagent.tasks.list";
}

impl TaskListService {
    pub fn new(list: Arc<dyn TaskList>) -> Self {
        Self(list)
    }
}

impl std::ops::Deref for TaskListService {
    type Target = Arc<dyn TaskList>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
