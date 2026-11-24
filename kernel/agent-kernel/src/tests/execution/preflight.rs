use super::*;

struct TooLarge;

impl KernelModelProvider for TooLarge {
    fn preflight(&self, _: &KernelModelRequest<'_>, _: &CallContext) -> Result<(), ErrorCategory> {
        Err(ErrorCategory::ResourceExhausted)
    }

    async fn complete(
        &self,
        _: KernelModelRequest<'_>,
        _: CallContext,
    ) -> Result<ModelReply, ErrorCategory> {
        panic!("超限请求不得派发");
    }
}

impl ModelCallObserver for TooLarge {
    fn started<'a>(
        &'a self,
        _: &'a CallContext,
        _: i64,
        _: TextBudgetSnapshot,
        _: &'a KernelModelRequest<'_>,
    ) -> ObservationFuture<'a> {
        panic!("编码预检拒绝后不得写入开始事实");
    }

    fn finished<'a>(
        &'a self,
        _: &'a CallContext,
        _: i64,
        _: u32,
        _: Result<(), ErrorCategory>,
        _: Option<TextBudgetSnapshot>,
    ) -> ObservationFuture<'a> {
        panic!("未派发调用无需结算");
    }
}

#[tokio::test]
async fn preflight_rejects_before_observation_or_model_budget_consumption() {
    let mut turn = running(2, 0);
    let gate = TextGateway::default();
    let kernel = Kernel::new(&TooLarge, &gate).with_model_observer(&TooLarge);
    let rejection = kernel
        .run_turn(&mut turn, input(), &context())
        .await
        .unwrap_err();
    assert_eq!(rejection.category, ErrorCategory::ResourceExhausted);
    assert_eq!(turn.budget.used_steps, 0);
}
