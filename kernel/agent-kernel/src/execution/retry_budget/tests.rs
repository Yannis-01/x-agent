use super::*;

#[test]
fn restores_original_usage_and_deadline_without_raising_limits() {
    let now = Instant::now();
    let original_deadline = now + Duration::from_secs(90);
    let snapshot = TextBudgetSnapshot::pending(
        Budget::new(12, 3),
        KernelUsage::default(),
        CheckpointTime::capture(original_deadline),
        KernelLimits::new(1024, 100, 20),
    )
    .unwrap()
    .settled(KernelUsage {
        input_tokens: 30,
        cost_micros: 7,
        ..KernelUsage::default()
    });
    let mut limits = KernelLimits::new(2048, 150, 30);
    let mut deadline = now + Duration::from_secs(1800);
    let (usage, _) = snapshot.restore(&mut limits, &mut deadline).unwrap();
    assert_eq!(usage.remaining_tokens(limits), 70);
    assert_eq!(usage.remaining_cost(limits), 13);
    assert!(deadline <= original_deadline + Duration::from_millis(5));
    assert!(deadline > now + Duration::from_secs(80));
}

#[test]
fn unknown_usage_and_elapsed_deadline_fail_before_dispatch() {
    let now = Instant::now();
    let mut limits = KernelLimits::new(1024, 100, 20);
    let mut next_deadline = now + Duration::from_secs(1800);
    let snapshot = TextBudgetSnapshot::pending(
        Budget::new(12, 3),
        KernelUsage::default(),
        CheckpointTime::capture(now),
        limits,
    )
    .unwrap();
    assert!(matches!(
        snapshot.restore(&mut limits, &mut next_deadline),
        Err(ErrorCategory::ResourceExhausted)
    ));
    assert!(matches!(
        TextRetryBudget::Recorded(snapshot).dispatch_deadline(limits, next_deadline),
        Err(ErrorCategory::ResourceExhausted)
    ));
    assert!(matches!(
        snapshot
            .settled(KernelUsage::default())
            .restore(&mut limits, &mut next_deadline),
        Err(ErrorCategory::Timeout)
    ));
    assert!(matches!(
        TextRetryBudget::Recorded(snapshot.settled(KernelUsage::default()))
            .dispatch_deadline(limits, next_deadline),
        Err(ErrorCategory::Timeout)
    ));
}
