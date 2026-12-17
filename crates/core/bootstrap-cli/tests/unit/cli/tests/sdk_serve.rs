use super::*;

static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Home(Option<std::ffi::OsString>, Option<std::ffi::OsString>);

impl Home {
    fn set(path: &std::path::Path) -> Self {
        let guard = Self(
            std::env::var_os("HOME"),
            std::env::var_os("USERPROFILE"),
        );
        unsafe {
            std::env::set_var("HOME", path);
            std::env::set_var("USERPROFILE", path);
            std::env::remove_var("CODEAGENT3_CONFIG_DIR");
        }
        guard
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        unsafe {
            for (name, value) in [("HOME", &self.0), ("USERPROFILE", &self.1)] {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }
}

#[test]
fn omitted_config_dir_defaults_to_the_user_cac_directory() {
    let _serial = SERIAL.lock().unwrap();
    let home = tempfile::tempdir().unwrap();
    let _guard = Home::set(home.path());
    let launch = ServerLaunch::new(None, None, None, None, None).unwrap();
    let options = launch_options(launch).unwrap();
    assert_eq!(options.data_dir, home.path().join(".cac"));
}
