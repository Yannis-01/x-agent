use super::*;

#[tokio::test]
async fn an_explicit_stop_notifies_a_live_service_without_killing_its_process() {
    let name = format!(
        r"Global\CodeAgent.Test.{}",
        hex::encode(getrandom::u64().unwrap().to_le_bytes())
    );
    let live = DrainEvent::create(&name).unwrap();
    assert!(DrainEvent::create(&name).is_err());
    let thread = std::thread::spawn(move || stop(&name));
    tokio::time::timeout(Duration::from_secs(2), live.wait())
        .await
        .unwrap();
    drop(live);
    thread.join().unwrap().unwrap();
}
