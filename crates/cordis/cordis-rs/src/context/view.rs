//! Stable view identity and provenance without retaining runtime authority.
use crate::{Context, FiberId};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

static NEXT_VIEW: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ContextViewId(u64);

#[derive(Clone, Debug)]
pub struct ContextView(Arc<View>);
#[derive(Debug)]
struct View {
    id: ContextViewId,
    parent: Option<ContextView>,
    owner: Option<FiberId>,
    base_url: Option<Arc<str>>,
    depth: usize,
}
impl ContextView {
    fn create(parent: Option<Self>, owner: Option<FiberId>, base_url: Option<Arc<str>>) -> Self {
        let id = NEXT_VIEW
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .expect("context view identity exhausted");
        let depth = parent.as_ref().map_or(0, |p| {
            p.depth().checked_add(1).expect("context depth exhausted")
        });
        Self(Arc::new(View {
            id: ContextViewId(id),
            parent,
            owner,
            base_url,
            depth,
        }))
    }
    pub(crate) fn root() -> Self {
        Self::create(None, None, None)
    }
    pub fn id(&self) -> ContextViewId {
        self.0.id
    }
    pub fn parent(&self) -> Option<Self> {
        self.0.parent.clone()
    }
    pub fn owner(&self) -> Option<FiberId> {
        self.0.owner
    }
    pub fn base_url(&self) -> Option<&str> {
        self.0.base_url.as_deref()
    }
    pub fn depth(&self) -> usize {
        self.0.depth
    }
}
impl Context {
    /// Clone preserves identity; each derived view retains its exact parent.
    /// Metadata can outlive disposal, but cannot recover a live Context.
    pub fn view(&self) -> ContextView {
        self.view.clone()
    }
    pub(crate) fn refresh_view(&mut self) {
        self.view = ContextView::create(
            Some(self.view.clone()),
            self.fiber_id,
            self.base_url.clone(),
        );
    }
    pub(super) fn derived(&self, mut child: Self) -> Self {
        child.refresh_view();
        child
    }
}
