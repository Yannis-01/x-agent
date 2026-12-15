use super::*;
use crate::env_access::enabled;
use serde_json::json;
use std::{fs, time::Instant};

/// UT for opt-out values and defaults.
#[test]
fn ut_switch() {
    for value in ["0", "false", "NO", "Off", " FALSE "] {
        assert!(!enabled(Some(value)));
    }
    for value in [
        None,
        Some(""),
        Some("1"),
        Some("yes"),
        Some("disabled"),
        Some("off!"),
    ] {
        assert!(enabled(value));
    }
}

/// UT for burst, rotation and size limits.
#[test]
fn ut_limits_and_rotation() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("requests.jsonl.gz");
    let now = Instant::now();
    let mut state = FileState::default();
    for _ in 0..10 {
        assert!(state.admit(now));
    }
    assert!(!state.admit(now));
    assert!(state.admit(now + std::time::Duration::from_secs(1)));
    assert!(accept_size(50 << 20, 65536));
    assert!(!accept_size(50 << 20, 65537));
    assert!(!accept_size(100 << 20, 1));
    assert!(!member_fits(0, (100 << 20) + 1));
    assert!(!member_fits(1 << 20, 100 << 20));
    assert!(member_fits(0, 100 << 20));
    for i in 0..5 {
        fs::write(&path, [i]).unwrap();
        rotate(home.path()).unwrap();
    }
    assert_eq!(
        fs::read(home.path().join("requests.3.jsonl.gz")).unwrap(),
        [2]
    );
    assert!(!home.path().join("requests.4.jsonl.gz").exists());
    assert_eq!(
        delta(&json!({"messages":[1,2]}), &json!({"messages":[1,2,3]})),
        json!([{"op":"add","path":"/messages/-","value":3}])
    );
}

/// UT for a saturated queue and an unwritable destination.
#[test]
fn ut_fail_open() {
    let (sender, _receiver) = std::sync::mpsc::sync_channel(1);
    let queue = Queue::new(sender);
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("blocked");
    fs::write(&path, b"occupied").unwrap();
    let item = || Entry::new(path.clone(), identity(), 1, Payload::Error(429, None));
    assert!(queue.submit(item()));
    assert!(!queue.submit(item()));
    let mut writer = Writer::default();
    writer.record(item());
    writer.record(item());
    assert_eq!(writer.write_failures, 2);
    let valid = home.path().join("valid");
    writer.record(Entry::new(
        valid.clone(),
        identity(),
        1,
        Payload::Error(503, None),
    ));
    assert!(valid.join(ACTIVE).is_file());
    assert_eq!(writer.write_failures, 2);
}

fn identity() -> Identity {
    Identity {
        session: "session".into(),
        agent: None,
        request: "id".into(),
        source: "sdk".into(),
    }
}

/// UT for a real rollover, skipped input, a cold restart and context replacement.
#[test]
fn ut_replay_boundaries() {
    use core_contracts::structured_model::{
        AdapterCall, AdapterMessage, CallPurpose, MessageContent, Role,
    };
    use std::io::Read;
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(ACTIVE);
    let mut writer = Writer::default();
    let now = Instant::now();
    let request = |n: u32| {
        let call = AdapterCall {
            messages: vec![AdapterMessage {
                role: Role::User,
                content: MessageContent::Text(n.to_string()),
            }],
            system: vec![],
            tools: vec![],
            metadata: Default::default(),
            purpose: CallPurpose::Primary,
            budget: None,
            task_budget: None,
            signal: Default::default(),
        };
        let snapshot = Snapshot {
            decision: None,
            model: "model".into(),
            call: Arc::new(call),
            controls: Default::default(),
        };
        let mut entry = Entry::new(
            home.path().into(),
            identity(),
            n,
            Payload::Request(Arc::new(snapshot)),
        );
        entry.at = now;
        entry
    };
    let lines = || {
        let mut text = String::new();
        flate2::read::MultiGzDecoder::new(fs::File::open(&path).unwrap())
            .read_to_string(&mut text)
            .unwrap();
        text.lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>()
    };
    for n in 1..=11 {
        writer.write(request(n)).unwrap();
    }
    let mut same = request(10);
    same.at = now + Duration::from_secs(1);
    writer.write(same).unwrap();
    let before = lines();
    assert_eq!(before.len(), 11);
    assert_eq!(before[10]["delta"], json!([]));
    let mut next = request(10);
    next.at = now + Duration::from_secs(2);
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(5 << 20)
        .unwrap();
    writer.write(next).unwrap();
    assert_eq!(lines()[0]["type"], "full");
    assert!(home.path().join("requests.1.jsonl.gz").exists());
    Writer::default().write(request(10)).unwrap();
    assert_eq!(lines()[1]["type"], "full");
    let replacement = home.path().join("replacement");
    fs::copy(&path, &replacement).unwrap();
    fs::remove_file(&path).unwrap();
    fs::rename(&replacement, &path).unwrap();
    writer.write(request(10)).unwrap();
    assert_eq!(lines()[2]["type"], "full");

    // A different file of exactly the same length must start its own chain.
    fs::copy(&path, &replacement).unwrap();
    fs::remove_file(&path).unwrap();
    fs::rename(&replacement, &path).unwrap();
    writer.write(request(10)).unwrap();
    assert_eq!(lines()[3]["type"], "full");
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(100 << 20)
        .unwrap();
    writer.write(request(10)).unwrap();
    assert_eq!(lines()[0]["type"], "full");
}

#[test]
fn delayed_append_cannot_recreate_a_deleted_session() {
    let home = tempfile::tempdir().unwrap();
    let session = home.path().join("session");
    fs::create_dir(&session).unwrap();
    let pending = Entry::new(
        session.join("llm"),
        identity(),
        1,
        Payload::Error(429, None),
    );
    fs::remove_dir(&session).unwrap();
    Writer::default().record(pending);
    assert!(!session.exists());
}

#[test]
fn ut_lazy_queue_spawns_only_on_first_submit_and_closes_when_idle() {
    let idle = Queue::lazy(|_| None);
    assert!(idle.close().is_none());

    let home = tempfile::tempdir().unwrap();
    let session_dir = home.path().join("session");
    fs::create_dir(&session_dir).unwrap();
    let lookup_dir = session_dir.clone();
    let active = Queue::lazy(move |id| (id == "session").then(|| lookup_dir.clone()));

    let llm_dir = session_dir.join("llm");
    let entry = Entry::new(llm_dir.clone(), identity(), 1, Payload::Error(429, None));
    assert!(active.submit(entry));

    let handle = active
        .close()
        .expect("lazy queue should spawn recorder thread after first submit");
    handle.join().unwrap();
    assert!(llm_dir.join(ACTIVE).is_file());
    assert!(!active.submit(Entry::new(
        llm_dir,
        identity(),
        1,
        Payload::Error(503, None),
    )));
}
