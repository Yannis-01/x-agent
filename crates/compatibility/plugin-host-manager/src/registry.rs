//! Loaded extension registry and event cursors.

use crate::protocol::{
    CommandDeclaration, HookDeclaration, HookGrant, ManifestReport, ToolDeclaration,
};
use crate::standard::standard_mode;
use serde_json::Value;
use std::collections::BTreeMap;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct LoadedPlugin {
    pub plugin_id: String,
    pub load_seq: u64,
    pub registered_at: u64,
    pub entry: Value,
    pub hooks: Vec<HookDeclaration>,
    pub tools: Vec<ToolDeclaration>,
    pub commands: Vec<CommandDeclaration>,
    pub subscriptions: Vec<String>,
    pub grants: Vec<HookGrant>,
    pub event_cursor: Option<String>,
}

impl LoadedPlugin {
    pub fn order_key(&self) -> (u64, u64, String) {
        (self.load_seq, self.registered_at, self.plugin_id.clone())
    }
}

#[derive(Debug, Default)]
pub struct PluginRegistry {
    plugins: BTreeMap<String, LoadedPlugin>,
}

fn declaration_supported(hook: &HookDeclaration) -> bool {
    standard_mode(&hook.event, hook.phase) == Some(hook.mode)
}

impl PluginRegistry {
    pub fn contains(&self, plugin_id: &str) -> bool {
        self.plugins.contains_key(plugin_id)
    }

    pub fn get(&self, plugin_id: &str) -> Option<&LoadedPlugin> {
        self.plugins.get(plugin_id)
    }

    pub fn plugin_ids(&self) -> Vec<String> {
        self.plugins.keys().cloned().collect()
    }

    pub fn sorted(&self) -> Vec<&LoadedPlugin> {
        let mut plugins: Vec<&LoadedPlugin> = self.plugins.values().collect();
        plugins.sort_by_key(|plugin| plugin.order_key());
        plugins
    }

    pub fn register(
        &mut self,
        report: &ManifestReport,
        entry: Value,
    ) -> Result<LoadedPlugin, String> {
        if self.contains(&report.plugin_id) {
            return Err("plugin is already loaded".to_owned());
        }
        if report.plugin_id.trim().is_empty() {
            return Err("plugin id is empty".to_owned());
        }
        if let Some(hook) = report
            .hooks
            .iter()
            .find(|hook| !declaration_supported(hook))
        {
            return Err(format!(
                "unsupported standard event declaration {}#{:?}:{:?}",
                hook.event, hook.phase, hook.mode
            ));
        }
        let mut hooks = report.hooks.clone();
        hooks.sort_by(|a, b| a.event.cmp(&b.event).then(a.hook.cmp(&b.hook)));
        let load_seq = self
            .plugins
            .values()
            .map(|plugin| plugin.load_seq)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or("load sequence exhausted")?;
        let registered_at = unix_millis();
        let plugin = LoadedPlugin {
            plugin_id: report.plugin_id.clone(),
            load_seq,
            registered_at,
            entry,
            hooks,
            tools: report.tools.clone(),
            commands: report.commands.clone(),
            subscriptions: report.subscriptions.clone(),
            grants: Vec::new(),
            event_cursor: None,
        };
        self.plugins
            .insert(plugin.plugin_id.clone(), plugin.clone());
        Ok(plugin)
    }

    pub fn set_grants(&mut self, plugin_id: &str, grants: Vec<HookGrant>) -> Result<(), String> {
        let plugin = self
            .plugins
            .get_mut(plugin_id)
            .ok_or_else(|| "plugin is not loaded".to_owned())?;
        plugin.grants = grants;
        Ok(())
    }

    pub fn unload(&mut self, plugin_id: &str) -> Result<(), String> {
        if self.plugins.remove(plugin_id).is_none() {
            return Err("plugin is not loaded".to_owned());
        }
        Ok(())
    }

    pub fn acknowledge(&mut self, plugin_id: &str, cursor: String) -> Result<(), String> {
        let plugin = self
            .plugins
            .get_mut(plugin_id)
            .ok_or_else(|| "plugin is not loaded".to_owned())?;
        let cursor_order = event_order(&cursor).ok_or_else(|| "invalid event cursor".to_owned())?;
        if let Some(current) = &plugin.event_cursor
            && event_order(current).is_some_and(|previous| cursor_order <= previous)
        {
            return Ok(());
        }
        plugin.event_cursor = Some(cursor);
        Ok(())
    }

    pub fn event_cursors(&self) -> HashMap<String, Option<String>> {
        self.plugins
            .iter()
            .map(|(plugin_id, plugin)| (plugin_id.clone(), plugin.event_cursor.clone()))
            .collect()
    }

    pub fn restore_event_cursor(&mut self, plugin_id: &str, cursor: Option<String>) {
        if let Some(plugin) = self.plugins.get_mut(plugin_id) {
            plugin.event_cursor = cursor;
        }
    }
}

fn event_order(event_id: &str) -> Option<(u128, u64)> {
    event_id
        .strip_prefix('e')
        .and_then(|rest| rest.split_once('.'))
        .and_then(|(epoch, sequence)| Some((epoch.parse().ok()?, sequence.parse().ok()?)))
}

fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| duration.as_millis().try_into().ok())
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "../tests/unit/registry.rs"]
mod tests;
