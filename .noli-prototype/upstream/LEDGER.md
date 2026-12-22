# Upstream ledger

One row per upstream stable release Noli took (UPSTREAM.md section 10). `scripts/upstream-sync.ts` adds a release's row with the merge date blank; fill it in, and the feature counts from `decisions.md`, when the merge lands on `staging`. Upstream files Noli edits: files changed between the previous renamed release and `staging`, not counting the lockfile.

| Tag     | Published  | Merged     | Commits | Conflicted paths | Upstream files Noli edits | Kept | Dropped | Adapted | Protocol change |
| ------- | ---------- | ---------- | ------- | ---------------- | ------------------------- | ---- | ------- | ------- | --------------- |
| v0.1.15 | 2026-12-08 | 2026-12-11 | base    | n/a              | 777                       | n/a  | n/a     | n/a     | n/a             |
| v0.1.16 | 2026-12-12 | 2026-12-12 | 1360    | 230              | 935                       | 38   | 18      | 6       | unchanged (2)   |
| v0.1.17 | 2026-12-19 | 2026-12-22 | 2562    | 439              | 1250                      | 41   | 29      | 12      | unchanged (2)   |
