//! Accepted configuration changes and the pre-publication hook for external settings edits.
use cordis_rs::Event;
use core_contracts::settings::ConfigSource;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangeTarget {
    SettingsLayer(ConfigSource),
    GlobalStore,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeOrigin {
    InternalWrite,
    ExternalChange,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsChange {
    pub target: ChangeTarget,
    pub path: PathBuf,
    pub project_root: Option<PathBuf>,
    pub origin: ChangeOrigin,
}
pub struct ConfigChanged;
impl Event for ConfigChanged {
    const NAME: &'static str = "config.changed";
    type Args = SettingsChange;
    type Output = ();
}
/// The hooks plugin returns the exit status of its ConfigChange policy. Status 2 vetoes publication.
pub struct ReviewSettingsChange;
impl Event for ReviewSettingsChange {
    const NAME: &'static str = "config.change.review";
    type Args = SettingsChange;
    type Output = i32;
}
