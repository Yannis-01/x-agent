use super::*;

impl Worker {
    pub(super) fn group_contexts(&self) -> BTreeMap<Arc<str>, crate::Context> {
        self.tree
            .groups
            .keys()
            .map(|key| {
                (
                    key.clone(),
                    self.tree
                        .context(Some(key))
                        .expect("existing group")
                        .clone(),
                )
            })
            .collect()
    }
    pub(super) fn group_snapshots(&self) -> BTreeMap<Arc<str>, LiveGroupSnapshot> {
        self.tree
            .groups
            .iter()
            .map(|(key, group)| (key.clone(), group.snapshot.clone()))
            .collect()
    }

    /// Notify the whole affected set before awaiting any member's cleanup.
    pub(super) async fn reconcile(
        &mut self,
        keys: &[Arc<str>],
        force: bool,
    ) -> Vec<LiveEntryResult> {
        for key in keys {
            let record = self.entries.get_mut(key).expect("tree entry exists");
            let blocked = !self
                .tree
                .enabled(record.access.parent.as_deref())
                .expect("existing parent");
            if blocked != record.access.blocked_by_group || force {
                record.access.blocked_by_group = blocked;
                record.scope_dirty |= force;
                record.changed();
            }
            if let Some(fiber) = &record.access.fiber
                && (record.scope_dirty || blocked || !record.access.enabled)
            {
                fiber.request_dispose();
            }
        }
        let mut results = Vec::with_capacity(keys.len());
        for key in keys {
            let record = self.entries.get_mut(key).unwrap();
            let parent = self.parent.with_context(
                record.access.entry.context(
                    self.tree
                        .context(record.access.parent.as_deref())
                        .expect("existing parent"),
                ),
            );
            let mut cleanup = None;
            let result = async {
                record.settle().await?;
                let desired = record.access.enabled && !record.access.blocked_by_group;
                let ended = record
                    .access
                    .fiber
                    .as_ref()
                    .is_some_and(|fiber| fiber.state().state == FiberState::Disposed);
                if record.access.fiber.is_some() && (record.scope_dirty || !desired || ended) {
                    cleanup = record.stop().await?;
                }
                if desired && record.access.fiber.is_none() {
                    record.access.fiber =
                        Some((record.start)(record.access.payload.clone(), parent).await?);
                    record.changed();
                }
                record.scope_dirty = false;
                Ok::<_, LiveLoaderError>(())
            }
            .await;
            results.push(LiveEntryResult {
                entry: record.access.snapshot(),
                cleanup,
                error: result.err(),
            });
        }
        results
    }

    pub(super) async fn move_entry(
        &mut self,
        key: &str,
        revision: u64,
        location: LiveLocation,
    ) -> Result<LiveEntryResult, LiveLoaderError> {
        let record = self.record(key, revision)?;
        let old = record.access.parent.clone();
        self.tree.context(location.parent.as_deref())?;
        self.tree.unlink(key, old.as_deref());
        self.tree
            .insert_node(LiveNode::Entry(key.into()), &location);
        let record = self.entries.get_mut(key).unwrap();
        let changed_parent = old != location.parent;
        record.access.parent = location.parent;
        record.changed();
        if !changed_parent {
            return Ok(LiveEntryResult {
                entry: record.access.snapshot(),
                cleanup: None,
                error: None,
            });
        }
        Ok(self
            .reconcile(&[key.into()], changed_parent)
            .await
            .pop()
            .unwrap())
    }

    pub(super) async fn change_group(
        &mut self,
        key: &str,
        revision: u64,
        action: GroupAction,
    ) -> Result<LiveGroupOutcome, LiveLoaderError> {
        check_revision(self.tree.group(key)?.snapshot.revision, revision)?;
        let keys = self.tree.entries(key)?;
        let only_reorder = matches!(&action, GroupAction::Move(_));
        let (force, remove) = match action {
            GroupAction::Enable(enabled) => {
                self.tree.set_enabled(key, revision, enabled)?;
                (false, false)
            }
            GroupAction::Configure(spec) => {
                let changed = self.tree.rebase(key, revision, None, Some(spec))?;
                (changed, false)
            }
            GroupAction::Move(location) => {
                let changed = self.tree.rebase(key, revision, Some(location), None)?;
                (changed, false)
            }
            GroupAction::Remove => {
                self.tree.set_enabled(key, revision, false)?;
                (false, true)
            }
        };
        let entries = if only_reorder && !force {
            keys.iter()
                .map(|key| LiveEntryResult {
                    entry: self.entries[key].access.snapshot(),
                    cleanup: None,
                    error: None,
                })
                .collect()
        } else {
            self.reconcile(&keys, force).await
        };
        let removed = remove && entries.iter().all(|entry| entry.error.is_none());
        let group = self.tree.group(key)?.snapshot.clone();
        if removed {
            self.tree.remove(key)?;
            for key in keys {
                let record = self.entries.remove(&key);
                let _ = panic_boundary::run(|| drop(record));
            }
        }
        Ok(LiveGroupOutcome {
            group,
            entries,
            removed,
        })
    }
}
