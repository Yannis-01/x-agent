use cordis_rs::{DetachedCleanup, OwnedCleanup};

fn require_clone<T: Clone>() {}

fn main() {
    require_clone::<OwnedCleanup>();
    require_clone::<DetachedCleanup>();
}
