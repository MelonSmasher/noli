# Auto effort

Rates invented tasks with the shipped Auto effort judge prompt on a Claude model, and grades each level against the levels a careful engineer would accept. It also times the judge, which sets its deadline in `apps/server/src/routing/Judge.ts`.

## Run

```sh
cd evals
pnpm auto-effort --model claude-sonnet-5-6 --out runs/effort
pnpm auto-effort --model claude-sonnet-5-6 --out runs/effort-new --baseline runs/effort/results.json
```

- It uses your local Claude login, or `ANTHROPIC_API_KEY`. `NOLI_EVAL_CLAUDE` names the `claude` executable when it is not on `PATH`.
- `--case <id>` limits the run to one case. Repeat the flag for more.
- `--samples <n>` rates each case that many times (default 3).
- `--cold` starts a new Claude process for every rating, which is how the first task after a quiet spell is judged. Without it, one process stays warm, as the server keeps it.
- A run writes `results.json` (each rating, its grade and its latency) and `summary.txt`.

A rating below the confidence a turn needs grades as the thread's last level when the case has a `previousLevel`, and as `unsure` otherwise. A case fails when half or more of its samples are not `right`.

## Cost

A full run is 63 short calls and takes about a minute.

## Add a case

Add an entry to `cases.ts` with an `id`, a `source`, the `task`, and `accept`: every level a careful engineer would call reasonable. Add an easy control for each hard case, so a prompt that rates everything up fails too. Set `previousLevel` for a follow-up message.
