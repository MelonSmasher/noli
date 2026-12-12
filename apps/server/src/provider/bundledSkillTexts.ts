/** Noli's review and council skills, rewritten for `delegate_task` roles and `noli_model_roles`. */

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
what is out of scope. For review or feedback, say in the task that the work is
read-only: no edits, commits, pushes, PR comments or delegation of its own.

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

If the review role is not configured, or the user named a model the review role
does not resolve to, report the blocker. Do not substitute a model.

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

export const BUNDLED_SKILLS: ReadonlyArray<BundledSkill> = [
  { name: "council", contents: council },
  { name: "review-loop", contents: reviewLoop },
];
