//! Workspace settings owned by this plugin.
use core_contracts::settings::*;

fn fields() -> &'static [FieldSpec] {
    static FIELDS: std::sync::LazyLock<Vec<FieldSpec>> = std::sync::LazyLock::new(|| {
        let mut fields = declared_fields(include_str!("settings_fields.json"));
        // The marketplace allowlist and denylist use exactly the same source variants.
        let mut blocked = fields
            .iter()
            .find(|f| f.path == "strictKnownMarketplaces")
            .expect("marketplace declaration")
            .clone();
        blocked.path = "blockedMarketplaces".into();
        fields.push(blocked);
        fields
    });
    &FIELDS
}

pub fn registration() -> Registration {
    Registration::new(crate::PLUGIN_ID, fields().iter().cloned())
}
