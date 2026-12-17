# /loop — schedule a recurring prompt

Usage: `/loop [interval] <prompt>`

Run a prompt or slash command on a recurring interval.

Intervals are `Ns`, `Nm`, `Nh` and `Nd` (for example `5m`, `30m`, `2h`, `1d`). The smallest interval is one minute. If no interval is given, the default is `10m`.

Examples:

- `/loop 5m /babysit-prs`
- `/loop 30m check the deploy`
- `/loop 1h /standup 1`
- `/loop check the deploy` (uses the default interval)
- `/loop check the deploy every 20m`

## Input

$ARGUMENTS

## Parsing (in priority order)

1. **Leading token**: if the first whitespace-delimited token matches `^\d+[smhd]$` (for example `5m`, `2h`), that is the interval and the rest is the prompt.
2. **Trailing "every" clause**: otherwise, if the input ends with `every <N><unit>` or `every <N> <unit-word>` (for example `every 20m`, `every 5 minutes`, `every 2 hours`), take that as the interval and remove it from the prompt. Only match when what follows "every" is a time expression: `check every PR` has no interval.
3. **Default**: otherwise the interval is `10m` and the entire input is the prompt.

If the resulting prompt is empty, show the usage line and stop.

Examples:

- `5m /babysit-prs` → interval `5m`, prompt `/babysit-prs` (rule 1)
- `check the deploy every 20m` → interval `20m`, prompt `check the deploy` (rule 2)
- `run tests every 5 minutes` → interval `5m`, prompt `run tests` (rule 2)
- `check the deploy` → interval `10m`, prompt `check the deploy` (rule 3)
- `check every PR` → interval `10m`, prompt `check every PR` (rule 3: "every" is not followed by a time)
- `5m` → the prompt is empty, so show the usage

## From Interval to Recurrence

The suffixes are `s` (seconds, rounded up to the next minute, at least one minute), `m` (minutes), `h` (hours) and `d` (days). Convert the interval like this:

| Interval | Recurrence | Notes |
|---|---|---|
| `Nm` where N is at most 59 | every N minutes | |
| `Nm` where N is 60 or more | every H hours | H is N divided by 60 and must divide 24 |
| `Nh` where N is at most 23 | every N hours | |
| `Nd` | every N days at midnight local time | |
| `Ns` | every `ceil(N/60)` minutes | the smallest interval is one minute |

If the interval does not divide its unit evenly (for example `7m` or `90m`), pick the nearest interval that does, and tell the user what you rounded it to before you schedule anything.

## Action

1. Schedule the recurring task with the scheduling capability of this session, using the recurrence from the table above and the parsed prompt, verbatim (slash commands are passed through unchanged). If this session has no tool or command for scheduling a recurring task, tell the user that recurring tasks are not available in this version, and stop.
2. Briefly confirm what is scheduled, how often it runs, and how the user can cancel it.
3. Then run the parsed prompt now. Do not wait for the first scheduled run. If it is a slash command, load it with the Skill tool; otherwise act on it directly.
