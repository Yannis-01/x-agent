use super::*;
use std::{convert::Infallible, time::Duration};

struct Ping;
impl Event for Ping {
    const NAME: &'static str = "once-late-hook";
    type Args = ();
    type Output = ();
}

#[tokio::test]
async fn callback_finishing_before_cleanup_hook_is_installed_is_not_lost() {
    let mut events = EventStore::default();
    let staged = events
        .prepare(
            0,
            &events.root_event_scope(),
            None,
            None,
            ListenerOptions::global().once(),
            &Listener::<Ping>::observer_sync(|_, ()| Ok(())),
        )
        .unwrap();
    let occurrence = staged.occurrence();
    events.publish(vec![staged]);
    // A different thread may invoke the just-published listener before listen
    // has returned its EffectHandle. Exercise that ordering deterministically.
    drop(occurrence.claim(true).unwrap());
    let generation = crate::effect::Generation::new(tokio::runtime::Handle::current(), None);
    let (sent, received) = tokio::sync::oneshot::channel();
    let effect = generation
        .register("late-once-cleanup", || async move {
            sent.send(()).unwrap();
            Ok::<_, Infallible>(())
        })
        .unwrap();
    occurrence.release_once_with(effect.downgrade());
    tokio::time::timeout(Duration::from_secs(1), received)
        .await
        .unwrap()
        .unwrap();
    effect.dispose().await.unwrap();
    generation.close().await;
}
