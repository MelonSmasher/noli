---
name: babysit-pr
description: Monitor a pull request through review and CI. Use when the user asks to monitor, watch, or babysit a PR.
---

# Babysit PR

Many repos have AI review bots. They're helpful, even if they are not always
right.

## Waiting

Never write your own watcher, polling loop, or `sleep` loop. Use one watcher
per PR: `noli_forge_watch`. Every watcher on a forge account shares one rate
limit.

When merging is authorized and local proof/review are complete, try the native
merge gate first; it captures current protection and CI evidence. Do not fetch
separate lifecycle/detail/CI pages to reconstruct it. If no checks or approvals
are required, merge directly without a watcher. Otherwise handle the actual
blockers, then start one watch for the pending work:

```json
{"action": "start", "number": "<pr>", "until": "ready"}
```

Noli wakes you with a message when a check fails, the required checks pass,
someone comments or reviews, a review bot finishes, new base commits touch this
PR's files, or the branch falls behind or conflicts. Read what happened with
`noli_forge_read_v1` `{"resource": "watch", "request": {"watch_id": "<id>"}}`.

- `ready`: native required checks green, no unresolved threads, and the branch
  is neither behind nor conflicted. No particular review bot is required.
- `green`: native required checks only, including an explicitly empty set.
- `pipeline-success`: actual provider pipeline/run success, independent of the
  required-check set. Use this for a request to babysit actual CI completion.
  Select one review number, `git_ref`, or exact returned `run` handle. Pending
  and running stay active; blocked/manual, missing and unknown observations
  need action, never count as success. Native failure/cancellation ends failed.
  Two stable successful observations must agree on head, run and attempt;
  provider allow-failure and optional-job semantics remain authoritative.
- `any-change`: end the watch on the first event.

Check/review watches end when their condition is met or the PR merges or closes.
`pipeline-success` keeps watching after merge/close until the pipeline succeeds
or fails; merging is not pipeline completion. Ref/review selections follow new
heads, while an exact run never switches to a newer run on the same ref. Watches
survive restarts. Starting the same target updates its condition or rearms an
ended watch, resetting success stability without creating a second watch.

- **Only the thread that owns the PR watches it.** If you are a subagent (a
  reviewer, a review-loop round, any `task` child), never call
  `noli_forge_watch`. The parent owns the PR. Do not watch PRs you are not
  working on.
- **A wake is news, not a merge decision.** Check the merge gate yourself.
- **Stop the watch when you hand off.** A watched thread shows as Waiting in
  Noli. When you stop (ready, blocked, or asking the user a question), call
  `noli_forge_watch` with `{"action": "stop", "watch_id": "<id>"}` first. A
  merge or close ends check/review watches, not pipeline-success watches.
- **A failed or offline watch** usually means the forge rate limit is used up.
  Check the headroom in `noli_forge_status` before you watch again. If
  `remaining` is near 0, wait for its reset with one background command, then
  watch again. Never watch again in a tight loop.

When an event needs no action, end your turn without a message. Never post or
say "still waiting".

## Forge rate limits

Noli's forge reads, writes, and watches for one account share its rate limits.
`noli_forge_status` reports the remaining headroom for each window (REST,
GraphQL, search). Use Noli's forge tools first. Use `gh` or `glab` only when
Noli cannot do the operation, and say why.

## Reviews

Only act on checks and comments newer than the latest push. Verify every bot
finding against the source before changing code. Fix real findings and CI
failures, distinguish repository failures from infrastructure flakes, and reply
with a written reason when dismissing false positives.

If the repo has `.macroscope/check-run-agents/*.md`, read those rules before you
reply to a Macroscope finding. Its findings cite them.

CodeRabbit is advisory. Treat its findings like any other finding, but never
wait for it and never hold a merge for it.

If a review bot leaves feedback you believe is not worth addressing, reply with
a written reason and resolve the comment. Use the `leaving-pr-comments` skill
for every comment posted on the user's behalf.

Screenshots and videos help as well, when you have a way to upload them.

Keep the PR at the size the user's goal needs. Review loops tend to grow a
PR one cheap-looking fix at a time. Fix real bugs in the intended case.
Decline the rest with a written reason, and list them as follow-ups:
unneeded tests, guards for edge cases that do not matter, extra integration
or compatibility, and small performance costs. Prefer the fix that deletes or
narrows code.

## Base branch and merging

Keep an eye on the PR's actual target branch and rebase when needed. The watch reports when
new base commits touch this PR's files, and when the PR becomes BEHIND or DIRTY
(on GitLab: the merge request needs a rebase, or has conflicts).
If an overlapping PR makes this one obsolete, stop monitoring, report it to the
user, and ask before closing the PR unless closure was explicitly authorized.

If nothing has changed, stay quiet rather than posting filler comments. A watch
is needed only while actual work is pending; its completion is not authorization
to merge. Merge only when the user requested it, through the current native
merge gate (or `glab`/`gh` if explicitly requested). Fetch the actual target before
merging; rebase and re-prove changes when behind or conflicting. Do not promote
other branches or deploy as part of landing on an integration branch.
