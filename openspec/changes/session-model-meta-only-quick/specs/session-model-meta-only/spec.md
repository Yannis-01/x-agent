## ADDED Requirements

### Requirement: Session model metadata
The model plugin SHALL use session metadata as the only persistent source for a session selection.

#### Scenario: Switch and restore
- **WHEN** a user changes the session model and reopens that session
- **THEN** selection, details and inference use the saved model even if a legacy table disagrees

#### Scenario: Fork at the latest or an earlier message
- **WHEN** a session explicitly switches to B, records a message, switches to A and forks at the latest or the earlier message
- **THEN** the fork inherits the selection at its cut, and later switches in the fork leave the parent unchanged across restart

#### Scenario: Missing metadata
- **WHEN** an authorized caller reads an existing session without a model
- **THEN** the plugin stores the effective default unless another selection has won

#### Scenario: Unknown session
- **WHEN** the session does not exist
- **THEN** the caller receives a not-found error and no metadata is written

#### Scenario: Model request metadata
- **WHEN** a model request has a session context
- **THEN** request metadata includes the session identifier and preserves the agent identifier
