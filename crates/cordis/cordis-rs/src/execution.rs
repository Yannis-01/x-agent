//! The awaited call chain. Detached work starts a new chain on its first poll.
//! One persistent stack preserves ordering between callbacks, leases and owners.
use crate::{event::ListenerOccurrence, lifecycle::FiberId, wait_graph::WaitNode};
use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Start a Promise-like operation at the call site. Dropping the returned wait
/// does not cancel already-started work. Keep the originating call chain across
/// the first inline poll and transfer to the runtime.
pub(crate) fn start<F>(
    queue: &crate::microtask::Microtasks,
    future: F,
) -> futures_util::future::BoxFuture<'static, Result<F::Output, crate::microtask::Stopped>>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let (call, _abort) = queue.start(STACK.scope(current(), future));
    call
}

struct Frame {
    active: AtomicBool,
    step: Step,
    parent: Option<Arc<Frame>>,
}
enum Step {
    Owner(FiberId),
    Node(WaitNode),
    Callback {
        node: WaitNode,
        occurrence: ListenerOccurrence,
    },
}
tokio::task_local! { static STACK: Option<Arc<Frame>>; }
fn current() -> Option<Arc<Frame>> {
    STACK.try_with(Clone::clone).ok().flatten()
}
fn frame(step: Step) -> Arc<Frame> {
    Arc::new(Frame {
        active: AtomicBool::new(true),
        step,
        parent: current(),
    })
}

pub(crate) fn current_node() -> Option<WaitNode> {
    let chain = current();
    let mut at = chain.as_deref();
    let mut owner = None;
    while let Some(frame) = at {
        if !frame.active.load(Ordering::Acquire) {
            at = frame.parent.as_deref();
            continue;
        }
        match &frame.step {
            Step::Owner(id) => {
                owner.get_or_insert(*id);
            }
            Step::Node(node) | Step::Callback { node, .. } => return Some(*node),
        }
        at = frame.parent.as_deref();
    }
    owner.map(WaitNode::Fiber)
}
pub(crate) fn current_owner() -> Option<FiberId> {
    let chain = current();
    let mut at = chain.as_deref();
    while let Some(frame) = at {
        if !frame.active.load(Ordering::Acquire) {
            at = frame.parent.as_deref();
            continue;
        }
        if let Step::Owner(id) = frame.step {
            return Some(id);
        }
        at = frame.parent.as_deref();
    }
    None
}
pub(crate) fn owners() -> Arc<[FiberId]> {
    let chain = current();
    let mut at = chain.as_deref();
    let mut result = Vec::new();
    while let Some(frame) = at {
        if !frame.active.load(Ordering::Acquire) {
            at = frame.parent.as_deref();
            continue;
        }
        if let Step::Owner(id) = frame.step {
            result.push(id);
        }
        at = frame.parent.as_deref();
    }
    result.reverse();
    result.into()
}
pub(crate) fn contains_callback(occurrence: &ListenerOccurrence) -> bool {
    let chain = current();
    let mut at = chain.as_deref();
    while let Some(frame) = at {
        if !frame.active.load(Ordering::Acquire) {
            at = frame.parent.as_deref();
            continue;
        }
        if let Step::Callback {
            occurrence: active, ..
        } = &frame.step
            && active.same(occurrence)
        {
            return true;
        }
        at = frame.parent.as_deref();
    }
    false
}
pub(crate) fn contains_node(target: WaitNode) -> bool {
    let chain = current();
    let mut at = chain.as_deref();
    while let Some(frame) = at {
        if !frame.active.load(Ordering::Acquire) {
            at = frame.parent.as_deref();
            continue;
        }
        if matches!(&frame.step, Step::Node(node) | Step::Callback { node, .. } if *node == target)
        {
            return true;
        }
        at = frame.parent.as_deref();
    }
    false
}
struct Active(Arc<Frame>);
impl Drop for Active {
    fn drop(&mut self) {
        self.0.active.store(false, Ordering::Release);
    }
}
async fn scoped<F: Future>(step: Step, future: F) -> F::Output {
    let frame = frame(step);
    let _active = Active(frame.clone());
    STACK.scope(Some(frame), future).await
}
fn scoped_sync<T>(step: Step, callback: impl FnOnce() -> T) -> T {
    let frame = frame(step);
    let _active = Active(frame.clone());
    STACK.sync_scope(Some(frame), callback)
}
pub(crate) async fn in_owner<F: Future>(id: FiberId, future: F) -> F::Output {
    scoped(Step::Owner(id), future).await
}
pub(crate) fn in_owner_sync<T>(id: FiberId, callback: impl FnOnce() -> T) -> T {
    scoped_sync(Step::Owner(id), callback)
}
pub(crate) async fn in_node<F: Future>(node: WaitNode, future: F) -> F::Output {
    scoped(Step::Node(node), future).await
}
pub(crate) fn in_node_sync<T>(node: WaitNode, callback: impl FnOnce() -> T) -> T {
    scoped_sync(Step::Node(node), callback)
}
pub(crate) async fn in_callback<F: Future>(
    node: WaitNode,
    occurrence: ListenerOccurrence,
    future: F,
) -> F::Output {
    scoped(Step::Callback { node, occurrence }, future).await
}
pub(crate) fn in_callback_sync<T>(
    node: WaitNode,
    occurrence: ListenerOccurrence,
    callback: impl FnOnce() -> T,
) -> T {
    scoped_sync(Step::Callback { node, occurrence }, callback)
}
pub(crate) async fn detached<F: Future>(future: F) -> F::Output {
    // Includes emit_now's first synchronous poll, before transfer to Tokio.
    STACK.scope(None, future).await
}
pub(crate) async fn inherit_owners<F: Future>(owners: Arc<[FiberId]>, future: F) -> F::Output {
    let mut chain = None;
    let mut active = Vec::new();
    for id in owners.iter() {
        chain = Some(Arc::new(Frame {
            active: AtomicBool::new(true),
            step: Step::Owner(*id),
            parent: chain,
        }));
        active.push(Active(chain.as_ref().unwrap().clone()));
    }
    let _active = active;
    STACK.scope(chain, future).await
}
