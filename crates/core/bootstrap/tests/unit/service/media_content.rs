use super::*;

#[test]
fn only_regular_media_files_without_aliases_are_served() {
    let home = tempfile::tempdir().unwrap();
    let path = home
        .path()
        .join("projects/project/session/media/image/image.png");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, vec![7u8; 2 * 1024 * 1024]).unwrap();
    assert_eq!(
        open_media(&path).unwrap().metadata().unwrap().len(),
        2 * 1024 * 1024
    );
    std::fs::hard_link(&path, home.path().join("alias")).unwrap();
    assert!(open_media(&path).is_err());
    assert!(open_media(path.parent().unwrap()).is_err());
    #[cfg(unix)]
    {
        let link = path.with_file_name("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(open_media(&link).is_err());
    }
}

#[test]
fn projection_externalizes_large_content_once_and_limits_combined_previews() {
    use codeagent_plugin_session_management::codeagent::session_media::SessionMedia;
    use serde_json::json;
    let sid = "11111111-1111-4111-8111-111111111111";
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("projects/project").join(sid);
    std::fs::create_dir_all(&root).unwrap();
    let media = SessionMedia::new(home.path()).unwrap();
    let writer = SessionMediaWriter::default();
    writer.bind(&media);
    let limits = StreamLimits::default();
    let data = vec![7u8; 2 * 1024 * 1024];
    let file = |bytes: &[u8]| json!({"type":"file","url":format!("data:image/png;base64,{}",STANDARD.encode(bytes))});
    let mut payload = json!({"part":file(&data)});
    project(&writer, sid, "message.part.updated", &mut payload, limits);
    let path = payload["part"]["url"].as_str().unwrap();
    assert!(path.starts_with(&format!("session-media://{sid}/image/")));
    assert_eq!(
        std::fs::read(
            root.join("media/image")
                .join(path.rsplit('/').next().unwrap())
        )
        .unwrap(),
        data
    );
    let mut copy = json!({"part":file(&data)});
    project(&writer, sid, "message.part.updated", &mut copy, limits);
    assert_eq!(payload, copy);
    assert_eq!(
        std::fs::read_dir(root.join("media/image")).unwrap().count(),
        1
    );
    let preview = file(&data[..24000]);
    let mut small = json!({"part":preview});
    project(&writer, sid, "message.part.updated", &mut small, limits);
    assert_eq!(small["part"], preview);
    let mut tool = json!({"part":{"type":"tool","state":{"attachments":vec![preview;10],"output":"x".repeat(32768)}}});
    project(&writer, sid, "message.part.updated", &mut tool, limits);
    assert!(
        tool["part"]["state"]["output"]
            .as_str()
            .unwrap()
            .contains("/plain/")
    );
    assert!(
        tool["part"]["state"]["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .all(|file| file["url"]
                .as_str()
                .unwrap()
                .starts_with("session-media://"))
    );
    assert!(serde_json::to_vec(&tool).unwrap().len() < limits.max_frame_bytes);
    let mut progress = json!({"output":"ok","fullOutput":"x".repeat(32768)});
    project(
        &writer,
        sid,
        "session.next.tool.progress",
        &mut progress,
        limits,
    );
    assert_eq!(progress["output"], "ok");
    assert_eq!(progress["fullOutput"], tool["part"]["state"]["output"]);
    // 领域信封记录：载荷是业务载荷，大输出同样外置成会话媒体。
    let mut domain_progress = json!({"output":"ok","full_output":"x".repeat(32768)});
    project(
        &writer,
        sid,
        "agent-runtime/loop.tool_call_progress",
        &mut domain_progress,
        limits,
    );
    assert_eq!(domain_progress["output"], "ok");
    assert_eq!(
        domain_progress["full_output"],
        tool["part"]["state"]["output"]
    );
    let mut domain_completed =
        json!({"result":{"Completed":{"content":"y".repeat(32768),"is_error":false}}});
    project(
        &writer,
        sid,
        "agent-runtime/loop.tool_call_completed",
        &mut domain_completed,
        limits,
    );
    assert!(
        domain_completed["result"]["Completed"]["content"]
            .as_str()
            .unwrap()
            .contains("/plain/")
    );
    drop(media);
    let mut closed = json!({"part":file(&data[..40000])});
    project(&writer, sid, "message.part.updated", &mut closed, limits);
    assert_eq!(closed["part"]["url"], "");
}

#[tokio::test]
async fn both_subscribers_receive_one_media_reference_instead_of_inline_image_bytes() {
    use crate::tests::sse_bus_support as support;
    use codeagent_plugin_session_management::codeagent::session_media::SessionMedia;
    let sid = "11111111-1111-4111-8111-111111111111";
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("projects/project").join(sid);
    std::fs::create_dir_all(&root).unwrap();
    let media = SessionMedia::new(home.path()).unwrap();
    let writer = SessionMediaWriter::default();
    writer.bind(&media);
    let mut state = ServerState::default();
    let _runtime = support::mount(&mut state).await;
    assert!(state.sse_event_bus().unwrap().bind_artifacts(
        move |session, event, payload, limits| {
            project(&writer, session, event, payload, limits)
        }
    ));
    let origin = home.path().to_str().unwrap();
    let binding = state
        .event_scopes()
        .unwrap()
        .0
        .bind_session(sid, origin, 1)
        .unwrap();
    let (_host, app) = support::router(state).await;
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("workspace", origin)
        .finish();
    let url = format!("/api/v2/event?{query}");
    let mut first = support::open(&app, &url, None, None).await;
    let mut second = support::open(&app, &url, None, None).await;
    support::next_event(&mut first, "server.connected").await;
    support::next_event(&mut second, "server.connected").await;
    let image = STANDARD.encode(vec![8; 2 * 1024 * 1024]);
    binding.publish("large-image".into(), time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
        "message.part.updated".into(),serde_json::json!({"sessionID":sid,"time":1,"part":{
        "id":"file","messageID":"msg","type":"file","sessionID":sid,"mime":"image/png","url":format!("data:image/png;base64,{image}")
    }})).await.unwrap();
    let (_, left) = support::next_event(&mut first, "message.part.updated").await;
    let (_, right) = support::next_event(&mut second, "message.part.updated").await;
    assert_eq!(left, right);
    let wire = left.to_string();
    assert!(wire.contains(&format!("session-media://{sid}/image/")));
    assert!(!wire.contains("base64"));
    assert!(wire.len() < 4096);
    assert_eq!(
        std::fs::read_dir(root.join("media/image")).unwrap().count(),
        1
    );
}

#[tokio::test]
async fn slow_reader_has_no_prefetch_and_revocation_blocks_the_very_next_chunk() {
    use futures_util::StreamExt;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    let file = tempfile::NamedTempFile::new().unwrap();
    let size = 2 * 1024 * 1024;
    std::fs::write(file.path(), vec![7; size]).unwrap();
    let granted = Arc::new(AtomicBool::new(true));
    let checks = Arc::new(AtomicUsize::new(0));
    let stream = || {
        let granted = granted.clone();
        let checks = checks.clone();
        Box::pin(authorized_chunks(
            file.reopen().unwrap(),
            size as u64,
            move || {
                checks.fetch_add(1, Ordering::SeqCst);
                granted.load(Ordering::SeqCst)
            },
        ))
    };
    let mut slow = stream();
    assert_eq!(slow.next().await.unwrap().unwrap(), vec![7; 64 * 1024]);
    tokio::task::yield_now().await;
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    granted.store(false, Ordering::SeqCst);
    for mut reader in [slow, stream()] {
        assert_eq!(
            reader.next().await.unwrap().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(reader.next().await.is_none());
    }
    granted.store(true, Ordering::SeqCst);
    let mut fresh = stream();
    let mut total = 0;
    while let Some(part) = fresh.next().await {
        let bytes = part.unwrap();
        assert!(bytes.len() <= 64 * 1024);
        total += bytes.len();
    }
    assert_eq!(total, size);
}
