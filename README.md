# Noli on T3 Code: prototype fork

> **Unofficial.** This branch is a prototype fork based on the T3 Code source code
> ([pingdotgg/t3code](https://github.com/pingdotgg/t3code), v0.1.15, commit `4a68c841`).
> It is not affiliated with, endorsed by or maintained by T3 Tools, Inc.
> "T3 Code", the T3 wordmark and the T3 icons are trademarks of T3 Tools, Inc. See
> [TRADEMARK.md](./TRADEMARK.md). The source code is MIT licensed; see [LICENSE](./LICENSE).

It answers one question: can a T3 Code fork run with [Noli Mesh](./mesh/) as its only way to reach
another machine? It can. The findings, the diffstat and the upkeep cost are in
[.noli-prototype/REPORT.md](./.noli-prototype/REPORT.md). The plan for moving Noli's features onto
this fork is in [.noli-prototype/PORT-PLAN.md](./.noli-prototype/PORT-PLAN.md).

## What changed from upstream

- **Removed:** T3 Connect and its relay, cloudflared, T3 account sign-in, SSH-managed
  environments, the Tailscale route, LAN pairing, telemetry, feedback upload and update checks.
- **Added:** an app-owned, supervised `noli-mesh` helper with private state, a Unix ingress that
  carries the helper-asserted identity, a loopback forwarder for outgoing routes, sessions mapped
  from the Mesh identity, a `mesh` command and a Mesh panel with emoji comparison.
- **Renamed:** the built bundles say "Noli" (`scripts/lib/product-name.ts`). The source still
  spells upstream's name, the T3 wordmark component and the upstream icons under `assets/` are
  still in the tree, and they must be replaced before anything built from this branch is released.

## Build and run

```sh
pnpm install
node mesh/stage-helper.ts
source .noli-prototype/env.sh
pnpm exec vp run --filter @t3tools/web --filter t3 --filter @t3tools/desktop build
node apps/server/dist/bin.mjs serve --base-dir "$PWD/.noli-prototype/envs/a" --port 3811 "$PWD"
```

Open the printed pairing URL, then Settings > Environments. `node apps/server/dist/bin.mjs mesh --help`
lists the terminal commands. The checks that the report cites are in `.noli-prototype/checks`.

## Upstream documentation

The upstream user and internals documentation is still under [docs/](./docs/README.md). Parts of
it describe features this fork removed.
