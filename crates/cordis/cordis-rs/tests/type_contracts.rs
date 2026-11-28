#[test]
fn publication_authority_and_read_views_are_enforced_by_the_type_system() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/fixtures/type_contracts/fail_*.rs");
    tests.pass("tests/fixtures/type_contracts/local_config.rs");
}
