## Purpose

规定兼容插槽对其旧数据的处理：导入成功后把该会话的旧文件搬进主后端的会话数据目录，之后不再持有该会话，旧文件因此随 `cd` 的会话目录迁移一起搬走、随会话删除一起清理；会话被删除而插槽仍持有它时，由插槽清掉旧数据。两者都不留下任何「已删除」记录：删除要么真的删掉旧数据，要么报错。

## ADDED Requirements

### Requirement: Legacy data is handed over into the session data directory after import

兼容插槽把会话翻译并导入主后端成功后，转录层 SHALL 调用插槽的 `handover_transcript`，把主后端为该会话准备的目录传给它：主后端能给出转录文件的位置时，该目录是转录文件所在项目目录下 `<会话 ID>/compat`，调用前已创建。插槽返回「已搬走」后，该会话 SHALL 只由主后端持有：列表不再从插槽补充它，删除它不需要登记「已删除」，它也不会被再次导入。

#### Scenario: Slot moves legacy files after import

- **WHEN** 主后端不持有该会话，插槽能承接它并支持交接，会话首次被读取
- **THEN** 插槽被翻译一次并被调用一次交接，收到的目录位于会话数据目录下的 `compat` 子目录；旧文件出现在该目录里，插槽不再持有该会话，列表只包含主后端的那一份

#### Scenario: Legacy files move with the session directory on cd

- **WHEN** 完成交接的会话切换工作目录，转录被迁移到新的项目目录
- **THEN** 会话目录连同其下的旧文件出现在新的项目目录里，原位置不再保留旧文件

#### Scenario: Legacy files are removed with the session directory on delete

- **WHEN** 完成交接的会话被删除
- **THEN** 主后端的转录与会话目录一起被删除，旧文件不再存在；之后的 `session_exists` 返回 `Ok(false)`，插槽没有被要求翻译

### Requirement: Handover never invalidates a completed import

交接 SHALL NOT 影响导入结果：主后端定位不到转录文件时不调用交接；插槽不搬运或搬运失败时，转录已经在主后端上，该会话 SHALL 按仍被插槽持有处理（列表合并、删除后隐藏、不再导入），读取不报错。

#### Scenario: Backend without a file location skips handover

- **WHEN** 主后端不能给出转录文件的位置（如内存后端），会话由插槽导入
- **THEN** 插槽没有被调用交接，会话仍由插槽持有，列表照常合并插槽的会话

#### Scenario: Failed handover keeps the import and the slot ownership

- **WHEN** 插槽的交接返回错误
- **THEN** 该会话的转录仍可从主后端读取，插槽仍持有该会话；删除后它不再出现在列表里，也不会被再次导入

### Requirement: Legacy data is removed by the slot when the session is deleted

会话被 `delete_transcript` 删除时，如果仍有兼容插槽持有它，转录层 SHALL 先调用这些插槽的 `delete_transcript`，不经过翻译与导入。插槽返回「已清除」后，转录层再删除主后端上的转录，该会话不再被任何一方持有。插槽持有该会话却不清除，或清除失败时，删除 SHALL 返回错误，主后端上的转录与插槽里的旧数据保持原样；转录层不登记任何「已删除」记录。

#### Scenario: Slot removes legacy data on delete

- **WHEN** 只在插槽里的会话被删除，而插槽支持清除旧数据
- **THEN** 插槽被调用一次清除，没有被要求翻译，主后端上没有新建转录；插槽不再持有该会话，之后它不出现在列表里，`session_exists` 返回 `Ok(false)`

#### Scenario: Slot cannot remove legacy data

- **WHEN** 一个插槽仍持有旧数据的会话被删除，而插槽清除失败或不支持清除
- **THEN** 删除返回错误，主后端上的转录（如有）可照常读取，该会话仍在列表里，旧数据仍留在插槽里
