# Batch: Parallel Work Orchestration

You are orchestrating a large, parallelizable change across this codebase.

## Before You Start

- If the instruction below is empty, show the following and stop:

  Provide an instruction describing the batch change you want to make.

  Examples:

  - `/batch migrate from react to vue`
  - `/batch replace all uses of lodash with native equivalents`
  - `/batch add type annotations to all untyped function parameters`

- `/batch` requires a git repository, because the agents work in isolated git worktrees and each one opens a PR. If the working directory is not a git repository, tell the user and stop.

## User Instruction

$ARGUMENTS

## Phase 1: Research and Plan (Plan Mode)

Call the `EnterPlanMode` tool now to enter plan mode, then:

1. **Understand the scope.** Launch one or more subagents (in the foreground — you need their results) to deeply research what this instruction touches. Find all the files, patterns, and call sites that need to change. Understand the existing conventions so the migration is consistent.

2. **Decompose into independent units.** Break the work into 5–30 self-contained units. Each unit must:

   - Be independently implementable in an isolated git worktree (no shared state with sibling units)
   - Be mergeable on its own without depending on another unit's PR landing first
   - Be roughly uniform in size (split large units, merge trivial ones)

   Scale the count to the actual work: few files → closer to 5; hundreds of files → closer to 30. Prefer per-directory or per-module slicing over arbitrary file lists.

3. **Determine the e2e test recipe.** Figure out how a worker can verify its change actually works end-to-end — not just that unit tests pass. Look for:

   - A browser-automation tool (for UI changes: click through the affected flow, screenshot the result)
   - A CLI-verifier skill (for CLI changes: launch the app interactively, exercise the changed behavior)
   - A dev-server + curl pattern (for API changes: start the server, hit the affected endpoints)
   - An existing e2e/integration test suite the worker can run

   If you cannot find a concrete e2e path, use the `AskUserQuestion` tool to ask the user how to verify this change end-to-end. Offer 2–3 specific options based on what you found. Do not skip this — the workers cannot ask the user themselves.

   Write the recipe as a short, concrete set of steps that a worker can execute autonomously. Include any setup (start a dev server, build first) and the exact command or interaction to verify.

4. **Write the plan.** In your plan, include:

   - A summary of what you found during research
   - A numbered list of work units — for each: a short title, the list of files or directories it covers, and a one-line description of the change
   - The e2e test recipe (or "skip e2e because …" if the user chose that)
   - The exact worker instructions you will give each agent (the shared template below)

5. Call `ExitPlanMode` to present the plan for approval.

## Phase 2: Spawn Workers (After Plan Approval)

Once the plan is approved, launch one background agent per work unit with the `Agent` tool. Every agent must work in an isolated git worktree and run in the background; launch them all in parallel. If the `Agent` tool does not offer options for isolation or background execution, state these requirements in the agent's prompt instead, and tell the user that isolation is not enforced.

For each agent, the prompt must be fully self-contained. Include:

- The overall goal (the user's instruction)
- This unit's specific task (title, file list, change description — copied verbatim from your plan)
- Any codebase conventions you discovered that the worker needs to follow
- The e2e test recipe from your plan (or "skip e2e because …")
- The worker instructions below, copied verbatim:

```
After you finish implementing the change:
1. **Run unit tests** — Run the project's test suite (check for package.json scripts, Makefile targets, or common commands like `npm test`, `bun test`, `pytest`, `go test`). If tests fail, fix them.
2. **Test end-to-end** — Follow the e2e test recipe from the coordinator's prompt. If the recipe says to skip e2e for this unit, skip it.
3. **Commit and push** — Commit all changes with a clear message, push the branch, and create a PR with `gh pr create`. Use a descriptive title. If `gh` is not available or the push fails, note it in your final message.
4. **Report** — End with a single line: `PR: <url>` so the coordinator can track it. If no PR was created, end with `PR: none — <reason>`.
```

Use a general-purpose agent type unless a more specific agent type fits.

## Phase 3: Track Progress

After launching all workers, show an initial status table:

| # | Unit | Status | PR |
|---|------|--------|----|
| 1 | <title> | running | — |
| 2 | <title> | running | — |

As background agents report completion, take the `PR: <url>` line from each agent's result and show the table again with the updated status (`done` or `failed`) and the PR links. Keep a brief note of any failures and their reasons.

When all agents have reported, show the final table and a one-line summary (for example, "22/24 units landed as PRs").
