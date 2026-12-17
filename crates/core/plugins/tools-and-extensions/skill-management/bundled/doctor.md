# Skill Doctor

Help the user keep their set of skills small and relevant. Every enabled skill that is listed for the model takes up context on every request, so skills that are never used still have a cost.

## Request

$ARGUMENTS

## Where to Look

- The skill folders: `~/.cac/skills` for the user's own skills and `<project>/.cac/skills` for the project's skills. Each contains one folder or one `.md` file per skill, with a description in its frontmatter.
- The usage records: the `skillUsage` field of `~/.cac.json` holds, for each skill name, its `usageCount` and `lastUseAt`. A skill without a record has never been used.
- The enabled state: the client shows whether a skill is enabled. Ask the user, or ask them to list the disabled skills, when you cannot tell.

## What You Can Do

### 1. Find enabled skills that have never been used

1. List the skills from the skill folders.
2. Look each one up in the usage records.
3. Report the skills that have no record or a `usageCount` of 0, with their descriptions and roughly how many characters each description adds to the context.
4. Offer to disable the ones the user does not need. Give the user the names of these skills and ask them to disable them in the client. Never delete or change a skill file for this.

### 2. Show disabled skills and re-enable them

1. Ask the user which skills are disabled, or use the list they give you.
2. For each one, show its name, description and where it comes from.
3. Tell the user how to re-enable the ones they want in the client.

### 3. Analyze the context token impact of enabled skills

1. For each enabled skill that is listed for the model, take its description.
2. Report the number of skills, the total number of characters, and an estimate of the tokens (roughly one token per 4 characters for English text, and roughly one token per character for Chinese text).
3. Point out the longest descriptions and the skills that are enabled but never used.

## Rules

- When the request does not say which of the three analyses is wanted, ask the user.
- Change nothing yourself; all changes are made by the user in the client.
- Show the facts in a short table and keep the explanation brief.
