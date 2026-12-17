# Skillify

$ARGUMENTS

You are capturing this session's repeatable process as a reusable skill.

## Your Session Context

Review this session: what was done in it, and the user's messages during the session. Pay attention to how the user steered the process, so that the skill captures their detailed preferences.

## Your Task

### Step 1: Analyze the Session

Before asking any questions, analyze the session to identify:

- What repeatable process was performed
- What the inputs and parameters were
- The distinct steps, in order
- The success artifacts or criteria of each step (for example not just "writing code", but "an open PR with CI fully passing")
- Where the user corrected or steered you
- What tools and permissions were needed
- What agents were used
- What the goals and success artifacts were

### Step 2: Interview the User

You will use the `AskUserQuestion` tool to understand what the user wants to automate. Important notes:

- Use `AskUserQuestion` for ALL questions. Never ask questions in plain text.
- For each round, iterate as much as needed until the user is happy.
- The user always has a freeform "Other" option to type edits or feedback. Do NOT add your own "Needs tweaking" or "I'll provide edits" option. Just offer the substantive choices.

**Round 1: High level confirmation**

- Suggest a name and a description for the skill based on your analysis. Ask the user to confirm them or to rename.
- Suggest the high-level goal or goals and specific success criteria for the skill.

**Round 2: More details**

- Present the high-level steps you identified as a numbered list. Tell the user that you will go into the detail in the next round.
- If you think the skill will need arguments, suggest arguments based on what you observed. Make sure you understand what someone would have to provide.
- If it is not clear, ask whether this skill should run inline (in the current conversation) or forked (as a sub-agent with its own context). Forked is better for self-contained tasks that do not need input from the user midway.
- Ask where the skill should be saved. Suggest a default based on context (workflows specific to one repository go to the repository, personal workflows used across repositories go to the user level). The options are:

  - **This repository** (`.cac/skills/<name>/SKILL.md`), for workflows specific to this project
  - **Personal** (`~/.cac/skills/<name>/SKILL.md`), which follows the user across all repositories

**Round 3: Breaking down each step**

For each major step, unless it is obvious, ask:

- What does this step produce that later steps need? (data, artifacts, IDs)
- What proves that this step succeeded and that you can move on?
- Should the user be asked to confirm before you proceed? This matters especially for irreversible actions such as merging, sending messages or destructive operations.
- Are any steps independent, so that they could run in parallel?
- How should the skill be executed? For example, always use a subagent to conduct the code review, or launch several agents for a set of concurrent steps.
- What are the hard constraints or hard preferences: things that must or must not happen?

You may do several rounds of `AskUserQuestion` here, one round per step, especially if there are more than 3 steps or many clarification questions. Iterate as much as needed.

IMPORTANT: Pay special attention to the places where the user corrected you during the session. They inform the design of the skill.

### Step 3: Write the SKILL.md

The file starts with a YAML frontmatter block, followed by the instructions:

```markdown
---
name: <lowercase words separated by hyphens>
description: <one sentence saying what the skill does>
when-to-use: <when the model should use the skill on its own>
argument-hint: "<what to pass>"
allowed-tools:
  - Read
  - Edit
---
<the instructions>
```

- `name`: lowercase words separated by hyphens. It is also the name of the skill's folder.
- `description`: one sentence that says what the skill does.
- `when-to-use` is CRITICAL. It tells the model when to use the skill on its own. Start it with "Use when" and include trigger phrases. Example: "Use when the user wants to cherry-pick a PR to a release branch. Examples: 'cherry-pick to release', 'CP this PR', 'hotfix'."
- `allowed-tools`: only the tools the skill needs.
- `arguments` and `argument-hint`: only when the skill takes parameters. Use `$ARGUMENTS` in the body where the arguments go.
- `context: fork`: only for self-contained skills that do not need input from the user midway.

### Step 4: Confirm and Save

Before writing the file, show the complete SKILL.md as a code block in your response so that the user can review it. Then ask for confirmation with `AskUserQuestion`, using a simple question such as "Does this SKILL.md look good to save?". Do NOT use the body field; keep the question short.

After writing, tell the user:

- Where the skill was saved
- How to invoke it: `/<skill-name> [arguments]`
- That they can edit the SKILL.md directly to refine it
