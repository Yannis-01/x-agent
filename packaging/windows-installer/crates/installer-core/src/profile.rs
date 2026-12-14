//! Loader and branding applicator for `installer-profile.json`.

use installer_plugin_api::{BrandingOverride, InstallerProfile, ProductBranding, Result};
use std::fs;
use std::path::Path;

/// Loads `<payload_dir>/installer-profile.json` if present (stripping optional UTF-8 BOM).
pub fn load_profile_optional(payload_dir: &Path) -> Result<Option<InstallerProfile>> {
    let path = payload_dir.join("installer-profile.json");
    if !path.is_file() {
        return Ok(None);
    }
    let raw = fs::read(&path)?;
    let clean = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&raw);
    let profile: InstallerProfile = serde_json::from_slice(clean)?;
    Ok(Some(profile))
}

/// Applies non-None fields from `ov` onto `branding`.
pub fn apply_branding_override(branding: &mut ProductBranding, ov: &BrandingOverride) {
    macro_rules! set_opt {
        ($field:ident) => {
            if let Some(val) = &ov.$field {
                branding.$field = val.clone();
            }
        };
    }
    set_opt!(app_name);
    set_opt!(product_id);
    set_opt!(version);
    set_opt!(build_label_zh);
    set_opt!(build_label_en);
    set_opt!(tagline_zh);
    set_opt!(tagline_en);
    set_opt!(publisher);
    set_opt!(license_title_zh);
    set_opt!(license_title_en);
    set_opt!(license_sections);
    set_opt!(default_user_install_subpath);
    set_opt!(default_all_users_install_subpath);
    set_opt!(default_data_subpath);
    set_opt!(core_component_name_zh);
    set_opt!(core_component_name_en);
    set_opt!(core_component_desc_zh);
    set_opt!(core_component_desc_en);
    set_opt!(runtime_badge_label);
    set_opt!(ecosystem_badge_zh);
    set_opt!(ecosystem_badge_en);
    set_opt!(env_check_subtitle_zh);
    set_opt!(env_check_subtitle_en);
    if let Some(val) = &ov.install_dir_env_var {
        if !val.trim().is_empty() {
            branding.install_dir_env_var = val.trim().to_string();
        }
    }
}
