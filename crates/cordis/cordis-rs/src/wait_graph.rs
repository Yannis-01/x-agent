//! 跟踪框架可观察的 Fiber、资源清理与事件回调等待。

use crate::lifecycle::FiberId;
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::Mutex,
};
use tokio::sync::oneshot;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum WaitNode {
    Fiber(FiberId),
    Effect(usize),
    Generation(usize),
    Callback(u64),
    Dispatch(u64),
    Lease(usize),
    Task(usize),
}

impl WaitNode {
    pub(crate) fn dispatch() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self::Dispatch(
            NEXT.try_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |id| id.checked_add(1),
            )
            .expect("dispatch wait identity exhausted"),
        )
    }
    pub(crate) fn current() -> Option<Self> {
        crate::execution::current_node()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RecursiveWait;

static WAITS: Mutex<Graph> = Mutex::new(Graph {
    next_id: 0,
    links: BTreeMap::new(),
    outgoing: BTreeMap::new(),
});

#[derive(Default)]
struct Graph {
    next_id: u64,
    links: BTreeMap<u64, Link>,
    outgoing: BTreeMap<WaitNode, BTreeSet<u64>>,
}

struct Link {
    from: WaitNode,
    to: WaitNode,
    interrupt: Option<oneshot::Sender<()>>,
}

struct Cycle {
    interruptible_link: Option<u64>,
}

impl Graph {
    fn cycle(&self, from: WaitNode, to: WaitNode) -> Option<Cycle> {
        if from == to {
            return Some(Cycle {
                interruptible_link: None,
            });
        }
        // A newly entered callback normally has no outgoing waits. Avoid a
        // graph traversal and allocation for this common, provably acyclic case.
        if !self.outgoing.contains_key(&to) {
            return None;
        }
        let mut visited = BTreeSet::new();
        let mut frontier = vec![(to, None)];
        while let Some((node, interruptible_link)) = frontier.pop() {
            if node == from {
                return Some(Cycle { interruptible_link });
            }
            if visited.insert(node)
                && let Some(edges) = self.outgoing.get(&node)
            {
                for &id in edges {
                    let link = self.links.get(&id).expect("indexed wait exists");
                    let candidate = link.interrupt.is_some().then_some(id);
                    frontier.push((link.to, candidate.or(interruptible_link)));
                }
            }
        }
        None
    }

    fn insert(&mut self, link: Link) -> u64 {
        let id = self.next_id;
        self.next_id = id.checked_add(1).expect("运行时等待编号已耗尽");
        self.outgoing.entry(link.from).or_default().insert(id);
        self.links.insert(id, link);
        id
    }

    fn remove(&mut self, id: u64) -> Option<Link> {
        let link = self.links.remove(&id)?;
        let outgoing = self
            .outgoing
            .get_mut(&link.from)
            .expect("wait source is indexed");
        outgoing.remove(&id);
        if outgoing.is_empty() {
            self.outgoing.remove(&link.from);
        }
        Some(link)
    }
}

pub(crate) struct WaitEdge {
    id: Option<u64>,
    interrupt: Option<oneshot::Receiver<()>>,
}

impl WaitEdge {
    pub(crate) fn enter(from: Option<WaitNode>, to: WaitNode) -> Result<Self, RecursiveWait> {
        let Some(from) = from else {
            return Ok(Self {
                id: None,
                interrupt: None,
            });
        };
        let mut graph = WAITS.lock().unwrap();
        if graph.cycle(from, to).is_some() {
            return Err(RecursiveWait);
        }
        let (signal, interrupt) = oneshot::channel();
        let id = graph.insert(Link {
            from,
            to,
            interrupt: Some(signal),
        });
        Ok(Self {
            id: Some(id),
            interrupt: Some(interrupt),
        })
    }

    pub(crate) fn mandatory(from: Option<WaitNode>, to: WaitNode) -> Self {
        let Some(from) = from else {
            return Self {
                id: None,
                interrupt: None,
            };
        };
        let (id, interrupted) = {
            let mut graph = WAITS.lock().unwrap();
            let mut interrupted = Vec::new();
            while let Some(cycle) = graph.cycle(from, to) {
                // 框架保留退出屏障和回调调用链，解除引入等待环的主动操作。
                let id = cycle
                    .interruptible_link
                    .expect("框架等待环至少包含一个可解除的调用方等待");
                interrupted.push(graph.remove(id).unwrap().interrupt.unwrap());
            }
            let id = graph.insert(Link {
                from,
                to,
                interrupt: None,
            });
            (id, interrupted)
        };
        for signal in interrupted {
            let _ = signal.send(());
        }
        Self {
            id: Some(id),
            interrupt: None,
        }
    }

    pub(crate) async fn until<T>(
        mut self,
        operation: impl Future<Output = T>,
    ) -> Result<T, RecursiveWait> {
        match self.interrupt.take() {
            Some(interrupt) => tokio::select! {
                biased;
                _ = interrupt => Err(RecursiveWait),
                result = operation => Ok(result),
            },
            None => Ok(operation.await),
        }
    }
}

impl Drop for WaitEdge {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            let removed = WAITS.lock().unwrap().remove(id);
            drop(removed);
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/wait_graph.rs"]
mod tests;
