## Purpose

规定 worktree 通过会话的运行时当前目录接口切换目录、经 session-meta 持久化 worktree 记录并在会话恢复时按记录恢复运行时目录；worktree 不直接修改会话内部状态，也不修改 `session_cwd` 与创建目录。

## ADDED Requirements

### Requirement: Session exposes a generic runtime cwd switch

`SessionApi` SHALL provide `change_current_cwd(session_id, target_dir)` that updates only the session's runtime current directory (`workspace.cwd` / `get_cwd`) and returns the previous directory. It SHALL NOT modify `session_cwd` (real working directory), `original_cwd` (created directory) or `session_project_dir` (data directory). The method SHALL have a default implementation returning `SessionError::Internal("change_current_cwd is not supported")`.

#### Scenario: Switch current cwd only
- **WHEN** a session is created in directory A and `change_current_cwd` switches to directory W
- **THEN** `get_cwd` returns W; `session_cwd` remains A; `get_create_cwd` returns A; `get_session_data_dir` is unchanged

#### Scenario: Default implementation
- **WHEN** a `SessionApi` implementor does not override `change_current_cwd`
- **THEN** the call returns `SessionError::Internal("change_current_cwd is not supported")`

### Requirement: Worktree only calls the session runtime cwd interface

`session-worktree` SHALL switch the session's current directory only through `SessionApi::change_current_cwd`. The session plugin SHALL NOT expose a worktree-named directory switch entry (`change_worktree_cwd`), and `SessionDirectoryLookup` SHALL only serve cleanup protection and archive mutual exclusion.

#### Scenario: Enter and exit worktree
- **WHEN** a session enters or exits a worktree
- **THEN** the current directory changes through `change_current_cwd`, and the session's real directory, created directory and data directory stay unchanged

### Requirement: Worktree entry persists a session-meta record

Entering a worktree SHALL write the worktree record to session-meta via `SessionMetaApi::set_session_meta` under plugin `session-worktree` and key `worktree`. If the write fails, the switch SHALL be rolled back to the previous directory and the entry SHALL fail without activating the worktree or emitting events. Exiting SHALL remove the record via `delete_session_meta_key`. Sessions with persistence disabled SHALL skip these writes.

#### Scenario: Successful entry
- **WHEN** a session enters a worktree
- **THEN** session-meta contains `(session-worktree, worktree)` for the session with the worktree record

#### Scenario: Meta write failure
- **WHEN** `set_session_meta` fails while entering a worktree
- **THEN** the entry returns an error, the current directory is restored, no enter event is emitted, and the worktree is not active

#### Scenario: Exit cleanup
- **WHEN** a session exits a worktree with either `Keep` or `Remove`
- **THEN** the session-meta record is deleted

### Requirement: Session restore recovers the runtime directory from meta

`session-worktree` SHALL subscribe to `session-management/session/state-restored` and read the worktree record from session-meta. When the recorded worktree directory exists, the listener SHALL restore the runtime current directory via `change_current_cwd` and publish the worktree enter event with `restored = true`. When the recorded directory no longer exists, it SHALL delete the meta record and switch the runtime directory back to `original_cwd`. Records whose `session_id` does not match the restored session SHALL be ignored.

#### Scenario: Restore with existing worktree
- **WHEN** a session with a persisted worktree record is reopened
- **THEN** `get_cwd` becomes the worktree path and a restored enter event is published

#### Scenario: Restore with missing worktree
- **WHEN** the persisted worktree directory has been removed before reopening
- **THEN** the meta record is deleted and `get_cwd` becomes the original directory
