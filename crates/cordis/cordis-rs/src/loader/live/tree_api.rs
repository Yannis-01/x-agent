use super::*;

impl LiveLoader {
    pub fn group_context(&self, key: &str) -> Option<crate::Context> {
        self.shared
            .catalog
            .read()
            .unwrap()
            .group_contexts
            .get(key)
            .cloned()
    }
    pub fn get_group(&self, key: &str) -> Option<LiveGroupSnapshot> {
        self.shared.catalog.read().unwrap().groups.get(key).cloned()
    }
    pub fn groups(&self) -> Vec<LiveGroupSnapshot> {
        self.shared
            .catalog
            .read()
            .unwrap()
            .groups
            .values()
            .cloned()
            .collect()
    }
    pub fn root_children(&self) -> Vec<LiveNode> {
        self.shared.catalog.read().unwrap().roots.clone()
    }
    pub async fn insert_group(
        &self,
        location: LiveLocation,
        key: impl Into<Arc<str>>,
        spec: LiveGroupSpec,
    ) -> Result<LiveGroupSnapshot, LiveLoaderError> {
        let (reply, response) = oneshot::channel();
        self.request(
            Command::CreateGroup {
                key: key.into(),
                location,
                spec,
                reply,
            },
            response,
        )
        .await
    }
    async fn group_change(
        &self,
        key: &str,
        revision: u64,
        action: GroupAction,
    ) -> Result<LiveGroupOutcome, LiveLoaderError> {
        let (reply, response) = oneshot::channel();
        self.request(
            Command::Group {
                key: key.into(),
                revision,
                action,
                reply,
            },
            response,
        )
        .await
    }
    pub async fn set_group_enabled(
        &self,
        key: &str,
        revision: u64,
        enabled: bool,
    ) -> Result<LiveGroupOutcome, LiveLoaderError> {
        self.group_change(key, revision, GroupAction::Enable(enabled))
            .await
    }
    pub async fn configure_group(
        &self,
        key: &str,
        revision: u64,
        spec: LiveGroupSpec,
    ) -> Result<LiveGroupOutcome, LiveLoaderError> {
        self.group_change(key, revision, GroupAction::Configure(spec))
            .await
    }
    pub async fn move_group(
        &self,
        key: &str,
        revision: u64,
        location: LiveLocation,
    ) -> Result<LiveGroupOutcome, LiveLoaderError> {
        self.group_change(key, revision, GroupAction::Move(location))
            .await
    }
    pub async fn remove_group(
        &self,
        key: &str,
        revision: u64,
    ) -> Result<LiveGroupOutcome, LiveLoaderError> {
        self.group_change(key, revision, GroupAction::Remove).await
    }
    pub async fn move_entry(
        &self,
        key: &str,
        revision: u64,
        location: LiveLocation,
    ) -> Result<LiveEntryResult, LiveLoaderError> {
        let (reply, response) = oneshot::channel();
        self.request(
            Command::MoveEntry {
                key: key.into(),
                revision,
                location,
                reply,
            },
            response,
        )
        .await
    }
}
