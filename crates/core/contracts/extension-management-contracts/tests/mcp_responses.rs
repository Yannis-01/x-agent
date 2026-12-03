use extension_management_contracts::responses::mcp::{
    McpConnectResponse200V1, McpConnectResponse200V2,
};
use serde_json::{from_value, json, to_value};

#[test]
fn changed_response_shapes_have_distinct_versioned_types() {
    let v1 = json!(true);
    let v2 = json!({"name": "test", "status": "connected"});
    let legacy = from_value::<McpConnectResponse200V1>(v1.clone()).unwrap();
    let current = from_value::<McpConnectResponse200V2>(v2.clone()).unwrap();
    assert_eq!(to_value(legacy).unwrap(), v1);
    assert_eq!(to_value(current).unwrap(), v2);
    assert!(from_value::<McpConnectResponse200V1>(v2).is_err());
    assert!(from_value::<McpConnectResponse200V2>(v1).is_err());
}
