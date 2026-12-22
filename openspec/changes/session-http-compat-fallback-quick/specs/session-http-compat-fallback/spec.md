## ADDED Requirements

### Requirement: session.list accepts negative limit as unbounded

`GET /session` SHALL accept a negative or non-finite `limit` query value and treat it as
not provided (no item limit), returning `200` with the session array. A finite
non-negative `limit` SHALL continue to bound the returned items, with `limit=0` returning an
empty array. Negative `offset`, `start`, and `end` SHALL continue to return `400`.

#### Scenario: Negative limit returns all sessions
- **WHEN** a client calls `GET /session?scope=all&limit=-1`
- **THEN** the response is `200` and contains the same sessions as `limit=999999`

#### Scenario: Zero limit returns empty array
- **WHEN** a client calls `GET /session?limit=0`
- **THEN** the response is `200` with `[]`

#### Scenario: Other negative bounds remain invalid
- **WHEN** a client calls `GET /session?offset=-1`, `start=-1`, or `end=-0.5`
- **THEN** the response is `400` with `session.invalid_request`

### Requirement: session.context returns inactive default for unknown sessions

`GET /session/{sessionID}/context` SHALL return `200` with a default context for a
validly-shaped session ID that does not exist: `session_id` echoes the request,
`token_budget` is an object, `summary` equals `"Session not active"`, and
`attachments` is an empty array. The request SHALL NOT create, open, or materialize the
session or its context. Existing sessions SHALL keep returning the computed context
usage and query waterfall fields.

#### Scenario: Unknown session returns default context
- **WHEN** a client calls `GET /api/v2/session/non-existent-session-id-12345/context`
- **THEN** the response is `200` with the echoed `session_id`, `summary` `"Session not active"`,
  a `token_budget` object, and `attachments: []`

#### Scenario: Unknown session lookup has no side effects
- **WHEN** the unknown-session context request completes
- **THEN** the session still does not exist and no context handle was registered

### Requirement: session.diff falls back to directory for unknown sessions

`GET /session/{sessionID}/diff` and `GET /session/{sessionID}/working-tree-diff` SHALL
NOT reject an unknown session ID. When the session does not exist, the diff target SHALL
fall back to the `directory` query parameter (relative paths resolved against the process
working directory), or the process working directory when `directory` is absent or blank.
The request SHALL NOT create or open the session. For existing sessions, the diff target
SHALL remain the session's bound workspace and working directory.

#### Scenario: Unknown session diff with directory
- **WHEN** a client calls `GET /api/v2/session/non-existent-session-id-12345/diff?directory=<workdir>`
- **THEN** the response is `200` with a JSON array and no error envelope

#### Scenario: Existing session ignores mismatched directory
- **WHEN** a client calls diff for an existing session with a relative or mismatched
  `directory` or `workspace` query
- **THEN** the response is `200` and identical to the request without those parameters
