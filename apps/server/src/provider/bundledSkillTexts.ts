/** Noli's bundled skills, rewritten for this fork's pull request, delegation and model role tools. */

export interface BundledSkill {
  readonly name: string;
  readonly contents: string;
}

const council = `---
name: council
description: Trigger this if the user says 'council'.
---

# Council

Bring in three delegates to help with the user's request, usually for review
or feedback. Use one strong model from each of three different providers.
Noli's council roles (\`council-1\`, \`council-2\`, \`council-3\`) choose those
models; the user routes each role to a different provider in Noli's settings.

Call \`noli_model_roles\` and read the three council roles. If a council role is
not configured, two roles resolve to the same provider, or a council member the
user named is not what the roles resolve to, report it instead of substituting.

Start all three delegates before waiting on any. For each role, call
\`delegate_task\` with \`modelRole\` set to the role (\`council-1\`, \`council-2\`,
\`council-3\`), \`mode: "async"\`, and its own \`clientRequestId\`. Do not pass a
target provider or model. Keep each \`taskId\` and \`childThreadId\`.

A delegate sees only its \`task\`, never this conversation. Put the request and
the relevant context in it: repository path, base, the diff command, intent and
what is out of scope. Noli runs each delegate read-only: it reads files and runs
\`git diff\`, \`git status\`, \`git log\` and \`git show\`, and cannot edit, commit,
push, comment or delegate. A delegate on Antigravity has no shell, so paste
the diff into its task. Delegates return findings to you; you act on them.

Completion wakes this thread. Do not poll; read each result with
\`task_status\`. Collect the responses and summarize the useful findings,
disagreements, and recommended next steps.

For a code review, ask each delegate for a score out of 10.
Count each full review pass as one round.
A fresh review after fixes starts a new round: send it to the same delegate
with \`noli_thread_send\` to its \`childThreadId\`, or start a new
\`delegate_task\` with the same \`modelRole\`.

If the work ends in a pull request, put the results in the PR description.
Name each delegate by the model its role resolved to.
Put this section before the model and harness line at the end:

\`\`\`markdown
## Council review

Rounds: 2

| Delegate | Round 1 | Round 2 |
| --- | --- | --- |
| Claude Opus | 7/10 | 9/10 |
| GPT | 8/10 | 10/10 |
| Gemini Pro | 7/10 | 9/10 |
\`\`\`

If a delegate gives no score, write \`no score\`. Do not invent one.
If the PR is open, edit its description with \`pull_request_update\`. Do not
post a comment for this. If there is no PR, put the same results in the final
reply only.

If you agree with their recommendations, make the changes and request a fresh
review after. Continue this process until all delegates are satisfied with the
outcome.

Do not let repeated reviews result in scope creep. It is your job to fight to
keep scope limited.
`;

const reviewLoop = `---
name: review-loop
description: Use when the user says "review loop" or "sol loop".
---

# review-loop

This is a workflow for making your code changes more correct before (or
sometimes after) filing a pull request. tl;dr - use Noli's review role to review
your code in a loop.

Make the most minimal possible changes to appease the reviewer. Be careful
of scope creep and don't be scared to push back.

## Budget

- Default: 3 rounds total. Round 1 is full. Later rounds check only
  changed code and open findings.
- Extend to 5 only for security, permissions, auth, data loss, or
  state/concurrency, while a blocker or should stays open with evidence. Or when
  the user asks.
- Stop early if a round returns only nits. Declined nits and comment,
  doc, or format-only fixes need no new round.
- One reviewer only. The reviewer must not delegate or start reviewers.
- Keep a ledger: id, severity, outcome, usage if returned. Never guess it.

## 1. Scope

Run \`git status --short\`. Do not stash, discard, or include unrelated
changes. Limit review to the change paths if they separate cleanly.
Otherwise stop and ask.

Find the base after \`git fetch origin\`:

- PR: read it with \`pull_request_read\` for its base branch and head SHA.
  Check out the branch only if clean. Confirm \`HEAD\` is the PR head, or ahead
  only by this change. Base: \`git merge-base HEAD origin/<baseRefName>\`.
- Local: \`git merge-base HEAD origin/<default-branch>\`. No remote: a base
  the user names, or \`HEAD\` for uncommitted changes only.

The change is base to working tree in those paths, with untracked files.
Use one diff command all rounds. State intent and out-of-scope in 1-2
sentences. Run covering checks. Do not send code this change breaks. Note
missing or pre-failing checks in the brief.

## 2. Start the reviewer

Call \`noli_model_roles\` and read the \`review\` role. Record its provider and
model. Start the reviewer with \`delegate_task\`, \`modelRole: "review"\`,
\`mode: "async"\` and a \`clientRequestId\`; the child runs on the review role
with Noli's fallbacks. Do not pass a target provider or model. Save the
\`taskId\` and \`childThreadId\`.

An unset review role uses the main model (\`inheritedFrom: "default"\`). If it is
still not configured, or the user named a model the review role does not
resolve to, report the blocker. Do not substitute a model.

Noli runs the reviewer read-only: it reads files and runs \`git diff\`,
\`git status\`, \`git log\` and \`git show\`; it cannot edit or call write tools.
If the review role's provider is Antigravity, which has no shell, paste the
diff output into the brief in place of the \`See:\` line.

Do not edit scoped files while review runs. Completion wakes this thread; read
the result with \`task_status\`. Do not poll or start a second reviewer.
Timeout, error, or no reply is not approval. On failure, \`task_cancel\`,
confirm it stopped, and restart with the ledger.

Round 1 brief (the reviewer sees only its task, no history):

\`\`\`
Review only. Do not edit, commit, push, comment on PRs, or delegate.
Repo: <abs path> Base: <sha> Intent: <intent> Out of scope: <scope> Checks: <results>
See: git diff <base> [-- <paths>]; git status --short (read untracked).
Read surrounding code. Find bugs, broken callers, mismatch with intent.
Skip style unless it hides a bug. Hold to the smallest change. Flag code,
tests, or guards the intent does not need. Other paths, rare cases, small
perf, extra compat: nits.
blocker = intended case wrong. should = real bug callers will hit, in intent. nit = rest.
Reply:
VERDICT: APPROVE or CHANGES
S1 [blocker|should|nit] <file>:<line> <claim>. Fix: <suggestion> (stable ids)
\`\`\`

## 3. Answer findings

Check each finding and severity yourself. Another path, rare case, or
small cost is a nit, whatever label it came with.

- Agree: smallest fix. Prefer delete or narrow over new lock, cache,
  helper, or option. Fix the case that happened. Add one focused test
  that fails without the fix, if intent needs it.
- Disagree: say why, with evidence (file:line, test, output).
- Out of scope or nit: decline in one line. List as follow-up.

Update the ledger. Re-run checks and \`git diff --shortstat <base>\`. If
review grew the diff, cut first. Do not agree just to end the loop.

## 4. Next round

Start one only if budget remains and a blocker or should is open, behavior code
changed, or approval does not cover the current behavior diff. Follow up the
saved reviewer with \`noli_thread_send\` to its \`childThreadId\`, or start a
fresh \`delegate_task\` with \`modelRole: "review"\`. Send the round 1 brief,
the ledger (\`fixed:\` / \`disagree:\` / \`declined:\` + evidence), the same base
diff, and the change since last round. Tell the reviewer: open ids and changed
code only. Mark each old id \`resolved\` or \`still open: <reason>\`.

## 5. Stop and ship

Agreed: APPROVE on the current behavior diff, no blocker or should open,
no concern of your own. Stuck: an item stays disputed after two replies,
or budget ends. Show both sides in 2-3 lines each. The user decides.
Budget end is not approval.

Do not push during the loop. Push after agreement only if the user asked
to push, ship, or update the PR. If you push to a PR, add above the model
blurb with \`pull_request_update\`:

\`Reviewed with review-loop: <N> rounds with <model>. Verdict: approved\`.

Report: rounds, model, what the reviewer changed, diff size before/after, fixed
and declined findings with reasons, usage if exposed (else say not), pushed or
not.
`;

const babysitPr = `---
name: babysit-pr
description: Monitor a pull request through review and CI. Use when the user asks to monitor, watch, or babysit a PR.
---

# Babysit PR

Many repos have AI review bots. They're helpful, even if they are not always
right.

## Waiting

Never write your own watcher, polling loop, or \`sleep\` loop. Use one watcher
per PR: \`watch_pull_request\`.

When merging is authorized and local proof and review are complete, check the
merge gate first with \`pull_request_read\` (\`include: ["checks", "threads"]\`):
state, \`mergeability\`, \`behindBy\`, check counts and unresolved threads. If
nothing is pending, merge directly without a watcher. Otherwise handle the
actual blockers, then start one watch for the pending work with
\`watch_pull_request\` and end your turn:

- \`until: "checks"\`: until checks finish, for a PR you hand to the user.
- \`until: "merged"\`: until it merges or closes, when you act on it yourself,
  such as merging after approval or waiting on auto-merge or a merge queue.

Noli wakes you with a message when a check fails, the required checks pass,
someone comments or reviews, the PR conflicts, and once when it merges or
closes. Handle the existing comments before you watch; only new ones wake you.
Read what happened with \`pull_request_read\` (\`include\` the sections you need)
and failing check output with \`ci_logs\`. The watch does not wake you when the
branch only falls behind; check \`behindBy\` yourself. The watch stays on
across wakes and restarts: do not call \`watch_pull_request\` again on a wake.

- **Only the thread that owns the PR watches it.** If you are a subagent (a
  reviewer, a review-loop round, any \`delegate_task\` child), never watch. The
  parent owns the PR. Do not watch PRs you are not working on.
- **A wake is news, not a merge decision.** Check the merge gate yourself.
- **Stop the watch when you hand off.** A watched thread shows as working in
  Noli. When you stop (ready, blocked, or asking the user a question), call
  \`unwatch_pull_request\` first. A merge or close ends the watch.

When an event needs no action, end your turn without a message. Never post or
say "still waiting".

Use the pull request tools first. Use \`gh\` or \`glab\` only when they cannot do
the operation, and say why.

## Reviews

Only act on checks and comments newer than the latest push. Verify every bot
finding against the source before changing code. Fix real findings and CI
failures, and distinguish repository failures from infrastructure flakes. Re-run
a flaky check with \`ci_rerun\`. Reply with a written reason when dismissing
false positives.

If the repo has \`.macroscope/check-run-agents/*.md\`, read those rules before you
reply to a Macroscope finding. Its findings cite them.

CodeRabbit is advisory. Treat its findings like any other finding, but never
wait for it and never hold a merge for it.

If a review bot leaves feedback you believe is not worth addressing, reply with
a written reason and resolve the thread with \`pull_request_respond\`. Use the
\`leaving-pr-comments\` skill for every comment posted on the user's behalf.

Screenshots and videos help as well, when you have a way to upload them.

Keep the PR at the size the user's goal needs. Review loops tend to grow a
PR one cheap-looking fix at a time. Fix real bugs in the intended case.
Decline the rest with a written reason, and list them as follow-ups:
unneeded tests, guards for edge cases that do not matter, extra integration
or compatibility, and small performance costs. Prefer the fix that deletes or
narrows code.

## Base branch and merging

Keep an eye on the PR's actual target branch and rebase when needed: when
\`behindBy\` is above 0 and new base commits touch this PR's files, or when
\`mergeability\` is \`conflicting\`.
If an overlapping PR makes this one obsolete, stop monitoring, report it to the
user, and ask before closing the PR unless closure was explicitly authorized.

If nothing has changed, stay quiet rather than posting filler comments. A watch
is needed only while actual work is pending; its completion is not authorization
to merge. Merge only when the user requested it, with \`pull_request_merge\` and
the \`headSha\` you just read as \`expectedHeadSha\` (or \`glab\`/\`gh\` if
explicitly requested). Fetch the actual target before merging; rebase and
re-prove changes when behind or conflicting. Do not promote other branches or
deploy as part of landing on an integration branch.
`;

const filePr = `---
name: file-pr
description: File a concise pull request. Use when the user asks to file, open, or create a PR.
---

# File PR

Before filing, check whether a PR for this branch already exists: call
\`pull_request_read\` without \`number\`, which reads the branch's PR. Review the
diff locally against the base branch (usually \`origin/main\`) to make sure its
contents match the goal.

PR titles usually become commit messages, so follow the repository's title
conventions. Look at recently merged PRs and Git history for examples. Prefer a
concise, human-readable title that explains why the change matters:

BAD

> ❌ perf(server): negotiate permessage-deflate on the websocket

GOOD

> ✅ perf(server): cut websocket frame size by 70%+ with gzipping

Open the description with a simple explanation of the problem based on the
user's original prompt, then briefly explain the solution. Do not lead with an
implementation inventory:

BAD

> ❌ Removed implicit workspace carry-over from every "new thread" entry point (cmd+n / cmd+shift+o, sidebar v1/v2 buttons, command palette). New threads inherit only the project from context; branch, worktree, and env mode always come from the configured defaults. Deleted buildContextualThreadOptions, startNewThreadInProjectFromContext, and the v1 sidebar's seed-context machinery.

GOOD

> ✅ My "new worktree" default was ignored when starting new threads on existing worktrees. Super unintuitive. Now your preferences always apply.

End the description with the public model name and harness that made the
changes, for example \`Created with <model> in Noli.\` Include subagent
models that wrote part of the change. Use the model name Noli reports.
If model identity is unavailable, name the harness without guessing a model.

Before submission, check the title, description, quotes, and attachments for
secrets and private details.

Open a real PR rather than a draft so review bots run. File it with
\`pull_request_create\` (\`title\`, \`body\`, and \`base\` when the target is not the
default branch; \`head\` when you work in another worktree). It pushes the
branch and returns the PR's canonical \`url\`; \`created: false\` means the branch
already had an open PR. Use \`gh\` or \`glab\` only when it cannot file the PR,
and say why. If the user also asked to babysit it, continue with the
\`babysit-pr\` skill.

Do not post a follow-up PR comment unless it serves the user's request. When a
comment is needed, use the \`leaving-pr-comments\` skill.
`;

const fullSend = `---
name: full-send
description: Trigger this if the user says 'full send'.
---

# Full Send

If the user triggered this, it's because they are not watching this thread, and
they want you to complete the work end-to-end autonomously. Your updates and
your final message go unread until long after you stop. You own the work from
its current state to a merged PR.

If the user did not explicitly request "full send" in some clear way, do not
assume full autonomy. If they did, everything below applies.

The user grants you permission to:

- Merge the PR once the merge gate passes.
- Force-push the PR's own branch with \`--force-with-lease\` after a rebase.
- Use the test methods that Proof needs, without asking first.

## Testing permission

A "full send" request is the permission. If a project file or other
instruction says to ask before a test method, or to leave testing to the
user, this request replaces that rule for this task.

That includes ask-first rules for computer use, browser automation,
simulators and devices, running the app or a dev server, screenshots, and
visual checks. Use the method that gives direct proof. List it in the
report.

Rules about how to test still apply. Follow rules that name the correct
command, fixture, or check. This permission only removes the ask-first or
leave-it-to-the-user step. If a preferred method cannot prove the change,
use a gated method under this permission.

It covers only the tests needed for this task. It does not add permission
for the steps under "Asking the user", such as production changes or data
deletion. It also does not bypass a harness or system approval prompt if
one appears.

## Steps

1. **Finish the change.** Complete the goal from the user's request with the
   smallest change that works. Fix the case that happened, not every case
   that could. If you are on the default branch, create a branch first.
2. **Prove it.** Get proof for every change you made. See "Proof".
3. **Get feedback.** Use the \`review-loop\` skill to verify changes.
4. **File the PR** with the \`file-pr\` skill. Rebase onto its actual target
   branch first: the user's explicit integration target takes precedence over
   the repository default. Add one short line explaining the proof.
5. **Babysit the PR** with the \`babysit-pr\` skill. Fix real findings and CI
   failures. Get proof for each fix before you push it.
6. **Merge** when the merge gate passes.
7. **Report** in your final message: the PR link, the merge commit, your proof,
   and each decision you made for the user.

Stay active from step 1 to step 7. If you end your turn while checks or bots are
pending, the work stops, because nobody will prompt you again. Wait with the
watcher from \`babysit-pr\`, so something wakes you when the PR changes. That is
\`watch_pull_request\` with \`until: "merged"\`. If you stop before the merge,
call \`unwatch_pull_request\` first.

## Proof

Proof is evidence you observed yourself in this session: command output, a
reproduction, a screenshot. Use the most direct proof the change allows:

- Reproduce the original failure, apply the fix, then watch the same
  reproduction pass.
- Run the checks that the repo's CI runs (typecheck, lint, tests).
- Add one focused test that fails without the fix, when the behavior has none
  and the repo has a test setup.
- For UI and runtime behavior, run the app and look at the change. Green mocked
  tests do not prove that the user experience works. Attach screenshots to the
  PR when they help and you have a way to upload them.

When you cannot find a way to prove a change, you do not have full confidence.
Ask the user.

## Merge gate

Full confidence means all of these are true on the latest commit:

- Your proof covers every change in the diff.
- Required checks are green, or the provider explicitly requires none.
- Findings from configured review bots are fixed or dismissed with a written
  reason. Do not wait for a bot that the repository does not use.
- No human review still requests changes.
- The branch is up to date with its actual target, and the forge reports it as
  mergeable.

Merge with the method the repo uses. Once local proof and review are complete,
read the gate once with \`pull_request_read\` (\`include: ["checks", "threads",
"comments"]\`): \`mergeability\`, \`behindBy\`, check counts, unresolved threads
and review comments. Then call \`pull_request_merge\` with the repo's \`method\`
and that read's \`headSha\` as \`expectedHeadSha\`, so a newer push is never
merged unseen. Read additional evidence only for a returned blocker.
If the user explicitly requests \`glab\` or \`gh\`, use that CLI instead; honor its
configured credentials and shell environment. Do not bypass protection.
If actual required work is pending, use the \`babysit-pr\` watcher. Do not start a
watch when there is nothing to wait for. For a merge queue or auto-merge (the
merge result's \`state\` stays \`open\`), observe the merged outcome. Never use
\`--admin\` or other bypasses, and never promote a downstream branch or deploy
unless the user requested it.

## Asking the user

A question in a normal message goes unseen, and the thread looks done. To ask
the user something, use your harness's question tool, so Noli shows the
question and marks the thread as needing input. Put all the context in the
question: the PR link, what blocks you, and the options with your
recommendation first.

Ask only when you cannot continue alone:

- You cannot prove the change.
- The merge gate cannot pass, and you cannot fix that yourself.
- The next step is outside the grant above: deleting data, touching production,
  changing things outside the repo, closing a PR, or force-pushing any other
  branch.
- The goal is ambiguous in a way that changes the result.
- Another PR makes this one obsolete.

Decide everything else yourself with sensible defaults, and list those decisions
in the report.

If no question tool is available, or it returns no answer, take the safe
path: leave the PR open and unmerged, and start your final message with the
question.
`;

const fullStop = `---
name: full-stop
description: Trigger this if the user says 'full stop'.
---

# Full Stop

Do the same work as \`full-send\`, but stop with the PR ready for the user to merge.
Never merge it.

Read [full-send](../full-send/SKILL.md) and follow its workflow, proof rules,
review, and babysitting steps. An explicit "full stop" request authorizes that
work without a separate "full send" request. That includes full-send's
testing permission. A "full stop" request is the permission for the test
methods Proof needs, even when a project file says to ask first, for
example before computer use. Use those methods directly. Its merge
permission does not apply. The overrides below take precedence.

## No merging

You may commit, push, rebase, fix conflicts, and use \`--force-with-lease\` on
this task's branch. Never merge, enable auto-merge, enter a merge queue, push
to the default branch, bypass branch protection, or delegate those actions.
Never call \`pull_request_merge\`.

Disable existing auto-merge and remove the PR from any merge queue before
work begins; check again before each push. \`pull_request_read\` reports
\`autoMergeEnabled\`, but the pull request tools do not switch these off, so use
\`gh\` or \`glab\` for this step and say why. Report these changes. If you cannot
prevent automatic merging, report the blocker before proceeding.

## Stop at the gate

Use full-send's merge gate as the readiness check. Replace its merge and
final report steps with a handoff. Proof and review must cover the final diff;
recheck behavior changes and meaningful conflict fixes before handoff.

Watch with \`watch_pull_request\` and \`until: "checks"\`. Before the handoff,
fetch the target branch and check the live PR with \`pull_request_read\`
(\`include: ["checks", "threads", "comments"]\`): head, base, checks, reviews,
and mergeability. Confirm it is open, not a draft, and not set to merge
without the user. If someone else merged it, report that instead.

- **Ready to merge:** the merge gate passes. Leave the PR open and unmerged.
- **Waiting for required approval:** only human approval remains. Confirm
  that this is the actual blocker.
- **Blocked:** explain what prevents readiness, what you tried, and what is
  needed. Follow full-send's rules for asking the user.

Call \`unwatch_pull_request\` before the handoff or a question.
Report the PR link, final head, verdict, proof, reviewer outcome, and remaining
risks. State whether the PR is still open and unmerged.
`;

const leavingPrComments = `---
name: leaving-pr-comments
description: Use whenever leaving comments on GitHub or GitLab.
---

# Leaving PR Comments

Prefix every agent-authored comment left on the user's behalf with this
note callout:

\`\`\`md
> [!NOTE]
> 🤖 **<model> responding on behalf of <user>**

Actual comment starts here.
\`\`\`

Use the verified public name of the model that wrote the comment, and the
user's name or forge login.

If Noli does not expose a model name, use the harness name, Noli. Do not guess.

Before posting, check the entire comment, including quoted text and
attachments, for secrets and private details.

Keep the attribution inside the note and the actual reply outside it. The
context line must start with the robot emoji. Do not add a horizontal rule,
Setext underline, heading, signature footer, or a second attribution.

Apply this format to top-level PR comments, inline review comments, replies to
bots or reviewers, and written explanations used before resolving or
dismissing feedback. Do not add it to PR descriptions, commit messages, or text
the user explicitly asked to post verbatim without attribution.

Write the comment itself in a direct style:

- Lead with the conclusion.
- Cite the relevant code, behavior, check, or reproduction.
- Keep it concise and avoid filler, canned thanks, or status narration.
- Distinguish verified facts from judgment.

Preview the final Markdown before posting so quoting and blank lines render as
shown. Post with \`pull_request_respond\`: without \`reviewThreadId\` for a
top-level PR comment, with the thread's \`reviewThreadId\` (from
\`pull_request_read\` \`include: ["threads"]\`) for a reply. Post inline comments
on lines with \`pull_request_review\` (\`verdict: "comment"\`, \`comments\`). Check
that the result returned the PR and, for a reply, \`replied: true\`. Resolve a
review thread (\`pull_request_respond\` with \`resolved: true\`) only after its
response was posted successfully.
`;

const modernize = `---
name: modernize
description: >-
  For getting old prs up to date. Use when asked to rebase a pr or
  "modernize".
---

# Modernize

Modernize the idea, not just the branch. A clean rebase does not prove that the
PR still belongs in the product.

## Guardrails

- Always check to make sure you have pulled latest origin for your branch, main
  branch, and any other branch related to your work before starting.
- Treat existing worktree changes as user-owned. Use a disposable worktree when
  the active worktree is dirty or is being used for other work.
- Modernizing authorizes rebasing and updating the PR branch. It does not
  authorize merging, closing, changing the base branch, or expanding scope.
- Never use an unqualified force push. Update a rebased branch with
  \`--force-with-lease\` against the head SHA observed before the rebase.
- Do not post a PR comment unless the user asked for one. Use the
  \`leaving-pr-comments\` skill for every comment posted on the user's behalf.

## Establish the PR's intent

Resolve the PR with \`pull_request_read\` (\`include: ["body", "checks",
"threads", "comments", "diff"]\`) and record its URL, state, base, head
repository and branch, current head SHA, author, checks, and review state. Read
the title, body, linked issues, commits, review threads, and complete diff.
State the smallest coherent goal the PR was trying to accomplish before judging
its implementation.

Fetch the latest remote base and PR head. Use the PR's actual base branch,
usually \`main\`, rather than assuming the local branch is current. Record the
merge base so the original PR and subsequent base-branch changes can be
compared separately.

## Check what changed around it

Inspect commits and diffs added to the base branch since the PR diverged. Search
merged and open PRs with \`pull_request_list\` (\`state\`, \`query\`) when titles,
code paths, or behavior suggest a replacement or competing implementation.

Look beyond overlapping lines:

- Has the same user-facing problem already been solved?
- Did APIs, types, schemas, dependencies, or architectural boundaries change?
- Do both sides now claim ownership of the same behavior or invariant?
- Was the code being changed deleted, moved, or intentionally simplified?
- Would landing the PR restore an old behavior or create two ways to do the
  same thing?
- Is the original benefit still large enough to justify the maintenance cost?

Do not describe a PR as current merely because Git reports no conflicts.

## Choose a disposition before pushing

Use one of these recommendations:

- **MODERNIZE**: the goal is still useful and the implementation remains the
  right shape. Rebase, resolve conflicts, test, and update the branch.
- **REWORK**: the goal is still useful, but a mechanical rebase would preserve
  the wrong implementation. Explain the smallest credible rewrite and stop
  before pushing unless the user also asked for that rework.
- **CLOSE**: the PR is superseded, obsolete, directionally wrong, or no longer
  worth its cost. Cite concrete evidence and stop. Do not spend time rebasing an
  obsolete branch, and do not close it without explicit permission.

Be willing to recommend \`CLOSE\`. Age alone is not evidence, and sunk effort is
not a reason to keep a PR alive.

## Rebase without losing intent

For a \`MODERNIZE\` disposition:

1. Create a safe local branch or disposable worktree at the recorded PR head.
2. Rebase its commits onto the freshly fetched base branch.
3. Resolve each conflict according to the PR's current intent and the base
   branch's newer invariants. If a conflict reveals a product or architecture
   disagreement, stop and reconsider the disposition instead of guessing.
4. Compare the pre-rebase and post-rebase commit series with \`git range-diff\`
   and inspect the final diff. Confirm that no intentional behavior disappeared
   and no already-landed behavior was reintroduced.
5. Run the repository's focused checks for the touched area. Distinguish real
   failures from pre-existing or infrastructure failures.
6. Push with \`--force-with-lease\` tied to the previously observed remote head.
   If the lease fails, fetch and reassess rather than overwriting new work.

Do not merge the PR.

## Report

Lead with \`MODERNIZE\`, \`REWORK\`, or \`CLOSE\` and the reason. Then summarize:

- meaningful changes on the base branch;
- conceptual conflicts or confirmation that none were found;
- the rebase and push result, if performed;
- checks run and their results;
- the remaining decision or work, with a link to the PR.

Separate observed facts from judgment. Say what could not be verified instead
of manufacturing confidence.
`;

const takeover = `---
name: takeover
description: Take over existing work. Use when the user asks to take over a PR, branch, or agent thread, or requests a takeover.
---

# Takeover

Take responsibility for finishing the original goal while preserving the
original contributors' credit. Do not defend an implementation just because
another agent already built it.

Read the source PR, branch, or thread, including review findings and the user's
later corrections: a PR with \`pull_request_read\`, an agent thread with
\`noli_thread_read\`. Resolve the handoff to the actual code and current head,
and account for uncommitted work. Treat the handoff as context, not proof.

For a replacement PR, import the original commits onto a new branch and add
your fixes separately. Honor an explicitly requested in-place or stacked
continuation instead. Do not overwrite unrelated work or change the original
PR without authorization.

Preserve Git authorship and existing co-author trailers. Credit the original
contributors in the PR description and link the original PR when there is one.
If the work will be squashed, preserve human author/co-author credit in the
merge commit too, using verified identities rather than guessed emails. Model
attribution is not a substitute for contributor credit.

Use \`modernize\` to update the continuation against its intended base and
current architecture. Rework what is necessary to finish the same goal, not
unrelated features. Simplify the implementation without dropping intended
behavior or surfaces. Recheck the source PR too: it may have improved while
you were working.

Independently verify the original failure and realistic workflows, following
repository guidance and permissions. Green mocked tests do not prove the user
experience works. State what remains unverified.

When the requested finish includes a PR, use \`file-pr\` to file or update it,
then \`babysit-pr\` rather than stopping at creation. Use \`leaving-pr-comments\`
for replies. Merge or close the original PR only when authorized.

Report what you inherited, what you changed, how you verified it, how credit
was preserved, and any remaining decision.
`;

export const BUNDLED_SKILLS: ReadonlyArray<BundledSkill> = [
  { name: "babysit-pr", contents: babysitPr },
  { name: "council", contents: council },
  { name: "file-pr", contents: filePr },
  { name: "full-send", contents: fullSend },
  { name: "full-stop", contents: fullStop },
  { name: "leaving-pr-comments", contents: leavingPrComments },
  { name: "modernize", contents: modernize },
  { name: "review-loop", contents: reviewLoop },
  { name: "takeover", contents: takeover },
];
