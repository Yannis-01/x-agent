use super::*;

#[test]
fn managed_admin_bearer_is_per_launch_and_not_the_stable_root() {
    let root = [3_u8; 32];
    let first = bearer().unwrap();
    let second = bearer().unwrap();
    assert_ne!(*first, *second);
    assert_ne!(*first, hex::encode(root));
    assert_eq!(first.len(), 64);
}
