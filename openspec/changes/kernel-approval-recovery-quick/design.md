## Context

Preparation must freeze effective arguments and obtain a pure permission verdict without interacting with users. Existing kernel approval facts, grant mirrors and fencing already provide the durable gate; the missing piece is connecting tool permission Ask and public replies to that domain.

## Goals / Non-Goals

Goals: never permit unanswered calls; preserve legacy Ask behavior; make pending approval queryable and answerable after restart; avoid duplicate prompts and cross-host verdict collisions.

Non-goals: install persistent Always rules through the kernel bridge (effective choice falls back to Once), or recreate lost process-local preparation tokens. A post-crash approval can be resolved durably, but execution remains unknown when its resident token is unavailable, preserving the existing receipt-reconciliation rule.

## Decisions

1. Read permission verdict directly from the issuing runtime opaque token, eliminating a process-global call-ID registry. Trusted kernel ToolPort discharges Ask only after validating a permit; legacy ToolPort still asks at execution.
2. Inject an assembly-scoped owner slot so generation replacement refreshes lookups without sharing another server's calls.
3. Store session/tool display context beside ledger records in an additive SQLite table. Public HTTP routes receive a host bridge through ApprovalConfig; no new cross-plugin Service contract is copied into Core.
4. Record answers using the existing policy adapter and grant mirror, then resume the exact owning run using current Cordis services and its snapshot revision. Terminal-state protection prevents answer reversal. Kernel grants cover one frozen call only.
5. Preserve receipt deduplication and fail closed after token loss. Recovery is not proof that a tool can safely be re-executed.

## Risks / Trade-offs

Approval creation, kernel pending facts and external publication are separate durable steps. Failures must not authorize execution. HTTP retries must tolerate an already committed identical answer. A changed answer cannot replace a terminal answer. Always follows the legacy effect-unavailable fallback to Once; the durable permission.replied event reports the effective Once choice. No persistent permission is claimed.

## Migration Plan

CREATE TABLE IF NOT EXISTS adds presentation metadata without rewriting existing ledger rows. New records include session and tool names. Prior records may lack presentation and use optional display fields. Keep proof logs in ignored tmp/pr454 until remote CI is verified.

## Validation

Tool preparation and both legacy Ask tests; kernel approval/grant policy tests; full production E2E including pending hard-kill recovery and live approval/rejection; workspace all-target locked check and static plugin/test-layout gates.
