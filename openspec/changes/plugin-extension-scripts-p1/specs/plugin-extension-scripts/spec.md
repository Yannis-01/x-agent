## ADDED Requirements

### Requirement: Enabled plugin extension scripts are registered
The system SHALL register every valid script under an enabled plugin's
`extensions/` directory with the extension sidecar during plugin reconcile.

#### Scenario: Plugin with one extension script
- **WHEN** an enabled plugin at any install scope contains `extensions/a.ts`
- **THEN** the system registers one plugin extension whose entry is the absolute
  path of `extensions/a.ts`

#### Scenario: Plugin without extensions directory
- **WHEN** an enabled plugin has no `extensions/` directory
- **THEN** the system registers no plugin extension for that plugin

#### Scenario: Nested extension scripts
- **WHEN** an enabled plugin contains `extensions/nested/b.js`
- **THEN** the system registers the nested script with a stable relative path
  `extensions/nested/b.js`

#### Scenario: Scripts beyond the per-plugin limit
- **WHEN** an enabled plugin contains more than 256 valid extension scripts
- **THEN** the system registers the first 256 in sorted order and reports the
  remaining files as skipped

#### Scenario: Scripts beyond the depth limit
- **WHEN** an enabled plugin contains a valid script deeper than eight directory
  levels under `extensions/`
- **THEN** the system skips it and reports it as skipped

#### Scenario: Hidden and dependency directories are skipped
- **WHEN** an enabled plugin contains scripts under `extensions/.hidden/` or
  `extensions/node_modules/`
- **THEN** the system registers none of those scripts

### Requirement: Plugin extension identity is stable and unique
The system SHALL identify a plugin extension by the tuple
`(plugin name, normalized version, marketplace, install scope, project directory,
install root, extension file)` and SHALL derive a deterministic plugin ID from that
tuple.

#### Scenario: Same installation reconciled twice
- **WHEN** the same plugin installation is reconciled twice without changes
- **THEN** both reconciliations produce the same plugin ID and the second one
  reports no registrations or removals

#### Scenario: Same file name in two plugins
- **WHEN** two enabled plugins each contain `extensions/index.ts`
- **THEN** the system creates two distinct index entries and two distinct plugin
  IDs

#### Scenario: Same plugin installed in two projects
- **WHEN** the same plugin and version are installed at project scope in `/p` and
  `/q` and both are enabled
- **THEN** the system creates two index entries and each is visible only to
  sessions inside its own project

#### Scenario: Same version reinstalled at a new path
- **WHEN** a plugin version is reinstalled from `/a` to `/b`
- **THEN** the system removes the `/a` entry and registers the `/b` entry

#### Scenario: Version shorthand is normalized
- **WHEN** an installed plugin records version `1.0`
- **THEN** the system uses `1.0.0` in the plugin ID

### Requirement: Disabled or removed plugin extensions are cleaned up
The system SHALL unregister plugin extensions that belong to plugins which are
disabled, removed, or no longer enabled after a reconcile.

#### Scenario: Plugin disabled
- **WHEN** a plugin with registered extension scripts is disabled and reconciled
- **THEN** the system unregisters all of that plugin's extension scripts

#### Scenario: Plugin version updated
- **WHEN** a plugin's version changes from `1.0.0` to `1.1.0`
- **THEN** the system unregisters the `1.0.0` entries and registers the `1.1.0`
  entries

#### Scenario: Cleanup while the extension unit is stopped
- **WHEN** a plugin extension is unregistered while the extension unit is not
  running
- **THEN** the system removes its local registration without starting the unit

#### Scenario: Cleanup failure is retried
- **WHEN** the extension unit rejects `plugin/unload`
- **THEN** the system keeps the local registration and retries on the next
  reconcile

#### Scenario: Registration failure is retried
- **WHEN** the extension unit rejects `plugin/load`
- **THEN** the system keeps the index entry in a pending-registration state and
  retries on the next reconcile

#### Scenario: Plugin management retires
- **WHEN** plugin management retires while the extension sidecar is still running
- **THEN** the system unregisters all plugin extensions before retiring other
  component registrations

#### Scenario: Retire with a failed unload
- **WHEN** plugin management retires and one plugin extension rejects
  `plugin/unload`
- **THEN** the system logs the failure and continues retiring the other plugin
  components

### Requirement: Project-scoped plugin extensions respect project boundaries
The system SHALL make a project-scoped or project-local plugin extension visible
only to sessions whose working directory is inside the plugin's project directory.
The policy SHALL apply to events, tools, SDK callbacks, and `$/active` notifications.

#### Scenario: Session inside the project
- **WHEN** a project-scoped plugin extension is registered for project `/p` and a
  session has working directory `/p/a`
- **THEN** the extension is visible to that session

#### Scenario: Session outside the project
- **WHEN** a project-scoped plugin extension is registered for project `/p` and a
  session has working directory `/q`
- **THEN** the extension is not visible to that session and receives none of its
  events, tools, SDK calls, or active-session notifications

#### Scenario: Unknown session working directory
- **WHEN** a project-scoped plugin extension is registered and a session has no
  recorded working directory
- **THEN** the extension is not visible to that session

#### Scenario: Session working directory arrives later
- **WHEN** a session is created without a recorded working directory and the
  working directory is recorded afterwards
- **THEN** the extension is denied before the record and allowed after it

#### Scenario: Restored session working directory
- **WHEN** a session is restored with a recorded working directory
- **THEN** the system records that working directory and applies the project policy

### Requirement: Extension entries must stay inside the plugin directory
The system SHALL reject plugin extension entries that resolve outside the plugin
installation root, including parent traversal, directory symbolic links, and file
symbolic links whose target is outside the root.

#### Scenario: Parent traversal entry
- **WHEN** an extension entry resolves to `../outside.ts`
- **THEN** the system rejects the entry and reports one failure

#### Scenario: Directory symbolic link
- **WHEN** a directory under `extensions/` is a symbolic link to a directory
  outside the plugin root
- **THEN** the system does not follow it and registers none of its files

#### Scenario: File symbolic link escaping the root
- **WHEN** an extension entry is a symbolic link whose target is outside the
  plugin root
- **THEN** the system rejects the entry and reports one failure

#### Scenario: File symbolic link inside the root
- **WHEN** an extension entry is a symbolic link whose target is a regular file
  inside the plugin root
- **THEN** the system accepts the entry

#### Scenario: Entry replaced after registration
- **WHEN** an extension file is replaced by a symbolic link pointing outside the
  plugin root after registration
- **THEN** the next load attempt rejects the entry

### Requirement: Legacy extension sources remain unchanged
The system SHALL preserve the discovery, plugin IDs, grants, and load order of
legacy user-level, project-level, configured, and npm extension sources.

#### Scenario: Legacy and plugin extensions coexist
- **WHEN** a legacy extension `foo@local` and a plugin extension with the same file
  name are both present
- **THEN** the legacy extension keeps its ID and grant while the plugin extension
  uses the `plugin-extension:` prefix

#### Scenario: Legacy file name collides with the plugin extension prefix
- **WHEN** a legacy extension file name would generate an ID starting with
  `plugin-extension:`
- **THEN** the system skips that legacy file and records a warning

### Requirement: Plugin extension tools are namespaced and execution-isolated
The system SHALL register plugin extension tools under a plugin-namespaced name.
Tool registration is process-global, matching legacy extension tools; the system
SHALL deny execution of a plugin extension tool when the owning extension is not
visible to the calling session.

#### Scenario: Two plugins declare the same tool name
- **WHEN** two plugin extensions declare a tool named `lookup`
- **THEN** both tools are registered under distinct plugin-namespaced names

#### Scenario: Project tool execution is denied outside the project
- **WHEN** a project-scoped plugin extension declares a tool and a session outside
  that project calls it
- **THEN** the call is denied with an out-of-scope error

#### Scenario: Project tool remains in the process-global catalog
- **WHEN** a project-scoped plugin extension declares a tool
- **THEN** the tool name is registered process-globally and execution remains
  session-gated

### Requirement: Reconcile reports plugin extension outcomes
The system SHALL report the number of registered, removed, and skipped plugin
extensions, and SHALL report each failure with its plugin identity, file, stage,
and reason.

#### Scenario: One invalid entry among valid entries
- **WHEN** a plugin contains one valid script and one escaping entry
- **THEN** the system registers the valid script, reports one failure, and logs
  the invalid entry

#### Scenario: Reload reports extension failures
- **WHEN** `server.reload` finds a broken plugin extension
- **THEN** the reload result reports the extension failure with its plugin and
  file identity

### Requirement: Plugin extensions can be disabled at runtime startup
The system SHALL honor `CODEAGENT_PLUGIN_EXTENSIONS`; when it is set to `0`,
`false`, `off`, or `no`, the system SHALL not publish the plugin extension service
and SHALL not register plugin extension scripts.

#### Scenario: Feature disabled
- **WHEN** the host starts with `CODEAGENT_PLUGIN_EXTENSIONS=0`
- **THEN** no plugin extension service is published and no plugin extension script
  is registered

#### Scenario: Feature disabled with legacy extensions
- **WHEN** the host starts with `CODEAGENT_PLUGIN_EXTENSIONS=0` and legacy
  extension entries exist
- **THEN** legacy extensions still load and no plugin extension script is registered

#### Scenario: Feature enabled by default
- **WHEN** the host starts without `CODEAGENT_PLUGIN_EXTENSIONS`
- **THEN** plugin extension scripts are registered for enabled plugins

### Requirement: Late sidecar mount is reconciled
The system SHALL reconcile plugin extensions when the extension sidecar publishes
its service after plugin management has already mounted.

#### Scenario: Sidecar publishes after five seconds
- **WHEN** plugin management mounts first and the extension sidecar publishes its
  service six seconds later
- **THEN** the plugin extensions are registered without a settings change or
  manual reload

#### Scenario: Plugin-only host mounts the sidecar
- **WHEN** the host has no legacy extension entries and one enabled plugin with an
  `extensions/` directory
- **THEN** the extension sidecar mounts and publishes the plugin extension service
