//! Ordered identity collection adapted from Cordis (Shigma, MIT).
//! See THIRD_PARTY_NOTICES.md. Entries are explicit Arc identities; dropping an
//! insertion token does not remove its entry.
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Side {
    Head,
    Tail,
}
struct State<T: ?Sized> {
    next: u64,
    head: BTreeMap<u64, Arc<T>>,
    tail: BTreeMap<u64, Arc<T>>,
    latest: HashMap<usize, (Side, u64)>,
}
impl<T: ?Sized> Default for State<T> {
    fn default() -> Self {
        Self {
            next: 0,
            head: BTreeMap::new(),
            tail: BTreeMap::new(),
            latest: HashMap::new(),
        }
    }
}
impl<T: ?Sized> State<T> {
    fn remove(&mut self, side: Side, id: u64) -> Option<Arc<T>> {
        let value = match side {
            Side::Head => self.head.remove(&id),
            Side::Tail => self.tail.remove(&id),
        }?;
        let key = Arc::as_ptr(&value) as *const () as usize;
        if self.latest.get(&key) == Some(&(side, id)) {
            self.latest.remove(&key);
        }
        Some(value)
    }
}
struct Inner<T: ?Sized>(Mutex<State<T>>);

/// `Arc<T>` is the counterpart of a TS object/WeakKey identity. Equality of T
/// does not merge entries. Head insertions run newest-first, tail oldest-first.
pub struct DisposableList<T: ?Sized> {
    inner: Arc<Inner<T>>,
}
impl<T: ?Sized> Clone for DisposableList<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}
impl<T: ?Sized> Default for DisposableList<T> {
    fn default() -> Self {
        Self {
            inner: Arc::new(Inner(Mutex::new(State::default()))),
        }
    }
}

pub struct ListDisposer<T: ?Sized> {
    inner: Arc<Inner<T>>,
    side: Side,
    id: u64,
}

enum Iteration<T: ?Sized> {
    Snapshot(std::vec::IntoIter<Arc<T>>),
    Live {
        inner: Arc<Inner<T>>,
        cursor: u64,
        done: bool,
    },
}
pub struct DisposableIter<T: ?Sized> {
    iteration: Iteration<T>,
}
impl<T: ?Sized> DisposableIter<T> {
    fn next_item(&mut self) -> Option<Arc<T>> {
        match &mut self.iteration {
            Iteration::Snapshot(values) => values.next(),
            Iteration::Live {
                inner,
                cursor,
                done,
            } => {
                if *done {
                    return None;
                }
                let next = inner
                    .0
                    .lock()
                    .expect("disposable list")
                    .tail
                    .range((
                        std::ops::Bound::Excluded(*cursor),
                        std::ops::Bound::Unbounded,
                    ))
                    .next()
                    .map(|(id, value)| (*id, value.clone()));
                match next {
                    Some((id, value)) => {
                        *cursor = id;
                        Some(value)
                    }
                    None => {
                        *done = true;
                        None
                    }
                }
            }
        }
    }
}
impl<T: ?Sized> Iterator for DisposableIter<T> {
    type Item = Arc<T>;
    fn next(&mut self) -> Option<Self::Item> {
        self.next_item()
    }
}

impl<T: ?Sized> IntoIterator for &DisposableList<T> {
    type Item = Arc<T>;
    type IntoIter = DisposableIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
impl<T: ?Sized> Clone for ListDisposer<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            side: self.side,
            id: self.id,
        }
    }
}
impl<T: ?Sized> ListDisposer<T> {
    pub fn dispose(&self) -> bool {
        let removed = {
            self.inner
                .0
                .lock()
                .expect("disposable list")
                .remove(self.side, self.id)
        };
        // T's destructor belongs to user code and runs outside the list lock.
        removed.is_some()
    }
}

impl<T: ?Sized> DisposableList<T> {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn len(&self) -> usize {
        let state = self.inner.0.lock().expect("disposable list");
        state.head.len() + state.tail.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn push(&self, value: Arc<T>) -> ListDisposer<T> {
        self.insert(value, Side::Tail)
    }
    pub fn unshift(&self, value: Arc<T>) -> ListDisposer<T> {
        self.insert(value, Side::Head)
    }
    fn insert(&self, value: Arc<T>, side: Side) -> ListDisposer<T> {
        let key = Arc::as_ptr(&value) as *const () as usize;
        let id = {
            let mut state = self.inner.0.lock().expect("disposable list");
            let id = state.next.checked_add(1).expect("list identity exhausted");
            state.next = id;
            match side {
                Side::Head => state.head.insert(id, value),
                Side::Tail => state.tail.insert(id, value),
            };
            state.latest.insert(key, (side, id));
            id
        };
        ListDisposer {
            inner: self.inner.clone(),
            side,
            id,
        }
    }
    /// Delete the most recently inserted occurrence of this identity. As in TS,
    /// deleting it does not make an older duplicate the next delete target.
    pub fn delete(&self, value: &Arc<T>) -> bool {
        let key = Arc::as_ptr(value) as *const () as usize;
        let removed = {
            let mut state = self.inner.0.lock().expect("disposable list");
            let Some(&(side, id)) = state.latest.get(&key) else {
                return false;
            };
            state.remove(side, id)
        };
        removed.is_some()
    }
    pub fn clear(&self) -> Vec<Arc<T>> {
        let (head, tail) = {
            let mut state = self.inner.0.lock().expect("disposable list");
            state.latest.clear();
            (
                std::mem::take(&mut state.head),
                std::mem::take(&mut state.tail),
            )
        };
        head.into_values().rev().chain(tail.into_values()).collect()
    }
    pub fn iter(&self) -> DisposableIter<T> {
        let state = self.inner.0.lock().expect("disposable list");
        let iteration = if state.head.is_empty() {
            Iteration::Live {
                inner: self.inner.clone(),
                cursor: 0,
                done: false,
            }
        } else {
            Iteration::Snapshot(
                state
                    .head
                    .values()
                    .rev()
                    .chain(state.tail.values())
                    .cloned()
                    .collect::<Vec<_>>()
                    .into_iter(),
            )
        };
        DisposableIter { iteration }
    }
}

impl<T: ?Sized + std::fmt::Debug> std::fmt::Debug for DisposableList<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let values: Vec<_> = {
            let state = self.inner.0.lock().expect("disposable list");
            state
                .head
                .values()
                .rev()
                .chain(state.tail.values())
                .cloned()
                .collect()
        };
        f.debug_list().entries(values).finish()
    }
}
