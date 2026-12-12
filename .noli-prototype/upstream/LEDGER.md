# Upstream ledger

One row per upstream stable release Noli took (UPSTREAM.md section 10). `scripts/upstream-sync.ts` adds a release's row with the merge date blank; fill it in, and the feature counts from `decisions.md`, when the merge lands on `next/staging`. Upstream files Noli edits: files changed between the previous renamed release and `next/staging`, not counting the lockfile.

| Tag     | Published  | Merged     | Commits | Conflicted paths | Upstream files Noli edits | Kept | Dropped | Adapted | Protocol change |
| ------- | ---------- | ---------- | ------- | ---------------- | ------------------------- | ---- | ------- | ------- | --------------- |
| v0.1.15 | 2026-12-08 | 2026-12-11 | base    | n/a              | 777                       | n/a  | n/a     | n/a     | n/a             |
