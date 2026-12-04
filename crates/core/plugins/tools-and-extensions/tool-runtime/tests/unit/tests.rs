use super::*;

#[test]
fn catalog_registers_describes_and_invokes_a_tool() {
    let mut catalog = ToolCatalog::default();
    catalog
        .register(
            ToolDescriptor {
                name: "echo".into(),
                version: "1".into(),
                schema: "{}".into(),
            },
            Ok,
        )
        .unwrap();
    assert_eq!(catalog.descriptors()[0].name, "echo");
    assert_eq!(catalog.invoke("echo", "ok".into()).unwrap(), "ok");
}

#[test]
fn catalog_rejects_duplicate_and_blank_names() {
    let mut catalog = ToolCatalog::default();
    let descriptor = ToolDescriptor {
        name: "echo".into(),
        version: "1".into(),
        schema: "{}".into(),
    };
    catalog
        .register(descriptor.clone(), |_| Ok(String::new()))
        .unwrap();
    assert_eq!(
        catalog.register(descriptor, |_| Ok(String::new())),
        Err(ToolCatalogError::Duplicate("echo".into()))
    );
    assert_eq!(
        catalog.register(
            ToolDescriptor {
                name: " ".into(),
                version: "1".into(),
                schema: "{}".into()
            },
            |_| Ok(String::new())
        ),
        Err(ToolCatalogError::BlankName)
    );
}

#[test]
fn catalog_preserves_handler_failure_as_invocation_error() {
    let mut catalog = ToolCatalog::default();
    catalog
        .register(
            ToolDescriptor {
                name: "fail".into(),
                version: "1".into(),
                schema: "{}".into(),
            },
            |_| Err("denied by executor".into()),
        )
        .unwrap();
    assert_eq!(
        catalog.invoke("fail", "input".into()),
        Err(ToolCatalogError::InvocationFailed(
            "denied by executor".into()
        ))
    );
}
