#[tokio::test]
async fn announcement_requires_both_services_and_reconciles_after_removal() {
    super::exercise().await;
}
