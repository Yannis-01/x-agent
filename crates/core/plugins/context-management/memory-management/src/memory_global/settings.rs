//! Configuration contract adapter for global memory.

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::LayerStatus;

/// Read whether the User layer is enabled from the configuration service.
pub async fn read_user_settings(provider: &SettingsProvider) -> bool {
    match provider.read_user().await {
        Ok(layer) => layer.status != LayerStatus::Disabled,
        Err(_) => true,
    }
}
