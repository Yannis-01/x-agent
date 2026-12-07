## Purpose

通过真实 Core 装配统一管理宿主文件访问。直接调用方可查询规范目标身份、对同一目标进行有界读取与条件变更，并在当前插件代次结束时排空持有的资源。

## ADDED Requirements

### Requirement: Typed local service

Core SHALL expose all eighteen operations through its mounted FileSystemService, using the profile working directory and independent whole-text and diff-basis byte budgets.

#### Scenario: Resolve and inspect a directory entry

- **WHEN** a caller resolves a file and its parent relative to the configured directory
- **THEN** process-path conversion and file URL identify the local file, containment includes the file, lstat identifies its entry, and list_dir returns its immediate name and target.

#### Scenario: Parent stops being a directory

- **WHEN** an already resolved target is queried after its parent directory has been replaced with a regular file
- **THEN** stat returns no entry. A mutation that requires the previously observed version returns StaleVersion and preserves the file that replaced the directory.

#### Scenario: Read through a byte window and stream

- **WHEN** a regular UTF-8 file exceeds the configured whole-text read limit
- **THEN** read_text reports TooLarge, read_byte_range returns the requested raw window and stream_text can yield the complete UTF-8 text. read_bytes enforces its caller-supplied limit.

### Requirement: Versioned changes and receipts

The local provider SHALL serialize changes to a target and return the result of the actual commit. A guarded change using an obsolete version SHALL fail before modifying its target.

#### Scenario: Edit, patch, move and delete using observed versions

- **WHEN** a caller writes a file, edits a literal, applies parsed hunks, moves the result and deletes the destination using the version obtained from list_dir
- **THEN** write_text, edit_text, patch_text, move_file and delete_file report their respective commits, the source disappears after a completed move and the destination disappears after deletion. A stale guard preserves the file.

#### Scenario: A stale edit or same-target move also exceeds the text budget

- **WHEN** an edit or patch presents an obsolete version together with oversized input, or a move presents identical targets together with an oversized patch
- **THEN** the first operation returns StaleVersion and the same-target move returns SameTarget. The provider leaves the file unchanged and does not allocate an unbounded request copy.

#### Scenario: A destination remains committed after source cleanup fails

- **WHEN** the destination has been published and the source no longer matches the observed identity
- **THEN** the receipt reports the committed destination and RemovalFailed for the source. The replacement source survives.

### Requirement: Subscription and tool ownership

Core SHALL retire filesystem resources on service shutdown. File tools SHALL use the returned data and enforce their own authorization and display limits.

#### Scenario: Shut down with open resources

- **WHEN** a caller retains a stream and a watch during Core shutdown
- **THEN** shutdown finishes, the retained service rejects new I/O, the retained stream terminates and closing the watch finishes. A ready subscription can signal invalidation before shutdown.

#### Scenario: Denied reads and bounded write previews

- **WHEN** a read fails tool authorization or an overwrite commits without an eligible before-image
- **THEN** the denied read performs no filesystem access, and the overwrite reports a committed change with the previous image marked unavailable.
