use environment_management_contracts::Field;
mod one {
    use super::*;
    environment_management_contracts::declare!(
        "first",
        Field::new("PATH"),
        Field::new("ENV_MISSING_X987")
    );
}
mod two {
    use super::*;
    environment_management_contracts::declare!("second", Field::new("HOME"));
}
#[test]
fn consumer_registers_through_cordis_and_releases_its_reader() {
    for _ in 0..2 {
        assert!(one::ENVIRONMENT.read("PATH").is_err());
        codeagent_environment_host::run(|| {
            assert_eq!(one::ENVIRONMENT.read("PATH")?, std::env::var_os("PATH"));
            assert_eq!(two::ENVIRONMENT.read("PATH")?, None);
            assert!(one::ENVIRONMENT.credential("PATH").is_err());
            // The local service may mount inside an existing CLI process.
            codeagent_environment_host::run(|| {
                assert_eq!(one::ENVIRONMENT.read("PATH")?, std::env::var_os("PATH"));
                assert_eq!(two::ENVIRONMENT.read("PATH")?, None);
                Ok(())
            })?;
            assert_eq!(one::ENVIRONMENT.read("PATH")?, std::env::var_os("PATH"));
            Ok(())
        })
        .unwrap();
        assert!(one::ENVIRONMENT.read("PATH").is_err());
    }
}
