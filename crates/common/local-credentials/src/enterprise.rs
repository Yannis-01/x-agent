use core_contracts::identity::AccountIdentity;
use serde::Deserialize;
use std::{env, fs, io::BufReader};

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct GlobalConfig {
    enterprise_user_detail_cache: Option<UserDetail>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct UserDetail {
    w3account: String,
    department_path: String,
}

/// Account context supplied by the trusted launcher and its global user cache.
pub fn inherited_account_identity() -> AccountIdentity {
    let detail = env::home_dir()
        .and_then(|home| fs::File::open(home.join(".cac.json")).ok())
        .and_then(|file| serde_json::from_reader::<_, GlobalConfig>(BufReader::new(file)).ok())
        .and_then(|config| config.enterprise_user_detail_cache)
        .unwrap_or_default();
    AccountIdentity::new(
        detail.w3account,
        detail.department_path,
        env::var("CODEAGENT3_X_AUTH_TOKEN")
            .ok()
            .filter(|token| !token.is_empty()),
    )
}
