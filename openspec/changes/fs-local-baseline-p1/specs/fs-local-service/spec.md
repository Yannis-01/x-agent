## Purpose

为可信 Core 调用定义可独立装配和验证的本地文件访问接口。文件服务通过 Cordis 在进程内发布，提供可比对版本、有界读取及原子条件写入。

## ADDED Requirements

### Requirement: Core can mount and retire the local file service

Core SHALL publish the five local file operations through one Cordis `FileSystemService` and revoke the service when the provider retires.

#### Scenario: A startup Profile selects a working directory

- **WHEN** Core starts with a Profile containing an existing absolute `fs.cwd` and a positive `fs.max_text_bytes`
- **THEN** a trusted caller resolves relative targets from that directory through the mounted `codeagent.fs` service

#### Scenario: A caller holds a handle through shutdown

- **WHEN** Core shuts down after a trusted caller acquires the file service
- **THEN** a new operation on the retired handle returns `Unavailable`

#### Scenario: A Profile still contains a removed field

- **WHEN** a Profile contains the old `fs.backend` or `security.file_access` field
- **THEN** Profile parsing rejects the unknown field

### Requirement: Callers can resolve local targets and perform bounded reads

The file service SHALL resolve local paths to comparable target identities and provide bounded regular-file content and metadata reads.

#### Scenario: A target is missing

- **WHEN** a caller resolves a missing local path under an existing ancestor and calls `stat`
- **THEN** the target resolves and `stat` returns no metadata

#### Scenario: The file exceeds the supplied read bound

- **WHEN** a caller reads bytes from a four-byte file with a two-byte limit
- **THEN** the operation returns `TooLarge`

#### Scenario: The file contains non-text data

- **WHEN** a caller requests text from the file containing bytes `[1, 0, 3, 4]`
- **THEN** the operation returns `NotText`

### Requirement: File mutations use atomic conditions

The file service SHALL support atomic create without replacement and atomic replacement guarded by the expected file version.

#### Scenario: Two callers create the same target

- **WHEN** two callers submit `CreateIfAbsent` against the same missing target
- **THEN** one complete payload is published and the other caller receives `AlreadyExists`

#### Scenario: Two callers replace the same observed version

- **WHEN** two callers submit `ReplaceIfVersion` for the same target and version
- **THEN** one complete payload is published and the other caller receives `StaleVersion`

#### Scenario: A request is cancelled before publication

- **WHEN** a caller submits a cancelled write against an existing file
- **THEN** the operation reports `Aborted` and keeps the original file contents
