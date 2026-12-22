use super::*;

fn usage_row() -> UsageRow {
    UsageRow {
        session_id: Some("session-1".into()),
        agent_id: Some("agent-1".into()),
        provider: "provider-1".into(),
        model: "model-1".into(),
        input_token: 10,
        output_token: 20,
        cache_read: 3,
        cache_create: 2,
        request_id: "request-1".into(),
    }
}

#[test]
fn usage_store_writes_all_columns() {
    let store = SqliteUsageStore::open_in_memory().unwrap();
    store.insert(&usage_row()).unwrap();

    let connection = store.connection.lock().unwrap();
    let stored: (
        Option<String>,
        Option<String>,
        String,
        String,
        i64,
        i64,
        i64,
        i64,
        String,
    ) = connection
        .query_row(
            "SELECT session_id, agent_id, provider, model,
                    input_token, output_token, cache_read, cache_create, request_id
             FROM usage",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            },
        )
        .unwrap();

    assert_eq!(stored.0.as_deref(), Some("session-1"));
    assert_eq!(stored.1.as_deref(), Some("agent-1"));
    assert_eq!(stored.2, "provider-1");
    assert_eq!(stored.3, "model-1");
    assert_eq!(stored.4, 10);
    assert_eq!(stored.5, 20);
    assert_eq!(stored.6, 3);
    assert_eq!(stored.7, 2);
    assert_eq!(stored.8, "request-1");
}

#[test]
fn usage_store_keeps_optional_columns_null() {
    let store = SqliteUsageStore::open_in_memory().unwrap();
    store
        .insert(&UsageRow {
            session_id: None,
            agent_id: None,
            ..usage_row()
        })
        .unwrap();

    let connection = store.connection.lock().unwrap();
    let (session_id, agent_id): (Option<String>, Option<String>) = connection
        .query_row("SELECT session_id, agent_id FROM usage", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(session_id, None);
    assert_eq!(agent_id, None);
}
