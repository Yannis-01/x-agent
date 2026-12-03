## Purpose

将规则系统作为权限核心之外的可接入评估扩展，提供运行中增删改规则数据与扩展匹配算法的能力。规则使用完整版本快照参与单次裁决，删除整个规则贡献不会要求修改权限模式、编排器或独立审批服务。

## ADDED Requirements

### Requirement: Generic rule contribution

The rule implementation SHALL implement the generic permission policy contract and SHALL expose rule management from its own component rather than from the permission core.

#### Scenario: Rule component installed or removed
- **WHEN** the rule contribution is registered or unregistered
- **THEN** subsequent evaluation plans include or omit it without modifying the permission orchestrator

### Requirement: Live rule transactions

The rule component SHALL support atomic Add, Update and Remove operations against an expected scope revision while the permission plugin remains running.

#### Scenario: Add a data rule
- **WHEN** a rule using an existing matcher is added at the current revision
- **THEN** a new revision is published and subsequent snapshots evaluate the new rule without remounting permission

#### Scenario: Conflicting writes
- **WHEN** two writers use the same expected revision
- **THEN** at most one commits and the other reports a revision conflict

#### Scenario: Invalid batch
- **WHEN** any rule in a submitted batch fails validation or references an unknown matcher
- **THEN** none of that batch is published and the prior revision remains active

#### Scenario: Persistence fails
- **WHEN** the configured rule store rejects the transaction
- **THEN** the in-memory active rule snapshot remains unchanged

### Requirement: Matcher extension

The rule component SHALL allow separately registered matching strategies, validate rules with their referenced matcher, and report unavailable or incompatible matching capabilities without treating affected rules as absent.

#### Scenario: New matching algorithm
- **WHEN** a new matcher is registered and a rule references it
- **THEN** that matching strategy participates without permission-core changes

#### Scenario: Referenced matcher unavailable
- **WHEN** an active rule references a matcher that cannot be invoked through Cordis
- **THEN** evaluation reports failure rather than skipping that rule

### Requirement: Stable rule snapshots

Each admitted policy snapshot SHALL evaluate against one complete compiled rule revision and SHALL NOT mix old and new rule entries or incompatible matcher versions.

#### Scenario: Rules change during evaluation
- **WHEN** one request holds revision 7 while revision 8 is published before another request acquires its snapshot
- **THEN** the first evaluates entirely against revision 7 and the second entirely against revision 8

#### Scenario: Matcher semantics incompatible
- **WHEN** current matching capabilities cannot interpret the compiled format of an active rule snapshot
- **THEN** evaluation reports incompatibility and rule publication requires a fully validated compatible compilation
