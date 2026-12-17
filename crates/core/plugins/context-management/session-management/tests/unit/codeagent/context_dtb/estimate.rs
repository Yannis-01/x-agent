use super::*;

#[test]
fn projects_tool_waves_and_keeps_the_configured_reserve_floor() {
    let config = DynamicTurnConfig::default();
    for (used, done, left, total, additional) in [
        (16, 2, 3, 40, 100),
        (17, 3, 7, 56, 100),
        (50, 2, 3, 125, 100),
        (63, 1, 1, 126, 101),
        (60, 3, 7, 200, 175),
        (100, 5, 10, 300, 275),
        (100, 5, 0, 100, 100),
        (8, 1, 1, 16, 100),
    ] {
        assert_eq!(projected_total(used, done, left), Some(total));
        assert_eq!(reserve(&config, total), additional);
    }
    let custom = DynamicTurnConfig {
        initial_budget: 8,
        additional_budget: 12,
        enabled: true,
    };
    assert_eq!(reserve(&custom, 19), 12);
    assert_eq!(reserve(&custom, 32), 24);
}

#[test]
fn rejects_undefined_and_unrepresentable_estimates() {
    assert_eq!(projected_total(10, 0, 5), None);
    assert_eq!(projected_total(u32::MAX, 1, u32::MAX), None);
    assert_eq!(projected_total(u32::MAX, u32::MAX, 1), None);
    assert_eq!(
        projected_total(u32::MAX - 1, u32::MAX - 1, 1),
        Some(u32::MAX)
    );
    assert_eq!(
        projected_total(1_000_000, 1_000_000, 1_000_000),
        Some(2_000_000)
    );
}
