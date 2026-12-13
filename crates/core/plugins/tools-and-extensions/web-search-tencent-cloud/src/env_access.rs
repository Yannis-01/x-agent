use crate::{ENV_SECRET_ID, ENV_SECRET_KEY, ENV_TIMEOUT_MS};
use environment_management_contracts::Field;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new(ENV_SECRET_ID).sensitive(),
    Field::new(ENV_SECRET_KEY).sensitive(),
    Field::new(ENV_TIMEOUT_MS),
);
