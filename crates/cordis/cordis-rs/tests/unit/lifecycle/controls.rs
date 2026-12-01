use super::*;
#[tokio::test]
async fn config_reference_cannot_read_a_successor_generation_even_if_the_old_gate_was_open() {
    let runtime = crate::Runtime::new(tokio::runtime::Handle::current());
    let fiber = runtime
        .context()
        .plugin(
            crate::sdk::FunctionPlugin::new("config-generation", |_, _: Arc<usize>| async {
                Ok::<_, std::convert::Infallible>(())
            }),
            1,
        )
        .await
        .unwrap();
    let generation = fiber.0.control.lock().unwrap().generation.clone().unwrap();
    let reference = ConfigRef::<crate::sdk::FunctionPlugin<usize>>::new(&fiber.0, &generation);
    assert_eq!(**reference.snapshot().unwrap().input, 1);
    let successor =
        crate::effect::Generation::new(tokio::runtime::Handle::current(), Some(fiber.id()));
    fiber.0.control.lock().unwrap().generation = Some(successor);
    assert!(matches!(
        reference.snapshot(),
        Err(ConfigReadError::Inactive)
    ));
    fiber.0.control.lock().unwrap().generation = Some(generation);
    fiber.dispose().await.unwrap();
}
