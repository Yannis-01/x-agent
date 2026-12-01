use super::{Arc, BoundDependency, HashMap, ServiceKey};
use std::{collections::HashSet, sync::Weak};
use tokio::sync::watch;

struct Signal(watch::Sender<()>);

pub(crate) struct DependencyWatch {
    keys: Vec<ServiceKey>,
    signal: Arc<Signal>,
    pub(super) receiver: watch::Receiver<()>,
}

impl DependencyWatch {
    pub(crate) async fn changed(&mut self) -> bool {
        self.receiver.changed().await.is_ok()
    }
}

pub(crate) struct DependencyNotifications(Vec<Arc<Signal>>);

impl DependencyNotifications {
    pub(crate) fn notify(self) {
        // 唤醒任务须在共享目录的锁外执行。
        for signal in self.0 {
            signal.0.send_replace(());
        }
    }
}

#[derive(Default)]
pub(super) struct DependencyIndex {
    watchers: HashMap<ServiceKey, Vec<Weak<Signal>>>,
}

impl DependencyIndex {
    pub(super) fn subscribe(&mut self, dependencies: &[BoundDependency]) -> DependencyWatch {
        let (sender, receiver) = watch::channel(());
        let signal = Arc::new(Signal(sender));
        let mut seen = HashSet::new();
        let keys: Vec<_> = dependencies
            .iter()
            .map(|dependency| dependency.key)
            .filter(|key| seen.insert(*key))
            .collect();
        for key in &keys {
            self.watchers
                .entry(*key)
                .or_default()
                .push(Arc::downgrade(&signal));
        }
        DependencyWatch {
            keys,
            signal,
            receiver,
        }
    }

    pub(super) fn unsubscribe(&mut self, watch: &DependencyWatch) {
        let signal = Arc::downgrade(&watch.signal);
        for key in &watch.keys {
            if let Some(entries) = self.watchers.get_mut(key) {
                entries.retain(|entry| !entry.ptr_eq(&signal) && entry.strong_count() != 0);
                if entries.is_empty() {
                    self.watchers.remove(key);
                }
            }
        }
    }

    pub(super) fn notifications(
        &mut self,
        keys: impl IntoIterator<Item = ServiceKey>,
    ) -> DependencyNotifications {
        let mut seen = HashSet::new();
        let mut notifications = Vec::new();
        for key in keys {
            if let Some(entries) = self.watchers.get_mut(&key) {
                entries.retain(|entry| {
                    let Some(signal) = entry.upgrade() else {
                        return false;
                    };
                    if seen.insert(Arc::as_ptr(&signal)) {
                        notifications.push(signal);
                    }
                    true
                });
                if entries.is_empty() {
                    self.watchers.remove(&key);
                }
            }
        }
        DependencyNotifications(notifications)
    }

    #[cfg(test)]
    pub(super) fn listener_count(notifications: &DependencyNotifications) -> usize {
        notifications.0.len()
    }
}
