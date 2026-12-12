# Noli on Noli: prototype fork

> **Unofficial.** This branch is a prototype fork based on the Noli source code
> ([melonsmasher/noli](https://github.com/melonsmasher/noli), v0.1.15, commit `4a68c841`).
> It is not affiliated with, endorsed by or maintained by MelonSmasher
> "Noli", the Noli wordmark and the Noli icons are trademarks of MelonSmasher See
> [TRADEMARK.md](./TRADEMARK.md). The source code is MIT licensed; see [LICENSE](./LICENSE).

It answers one question: can a Noli fork run with [Noli Mesh](./mesh/) as its only way to reach
another machine? It can. The findings, the diffstat and the upkeep cost are in
[.noli-prototype/REPORT.md](./.noli-prototype/REPORT.md). The plan for moving Noli's features onto
this fork is in [.noli-prototype/PORT-PLAN.md](./.noli-prototype/PORT-PLAN.md).

## What changed from upstream

- **Removed:** Noli Connect and its relay, cloudflared, Noli account sign-in, SSH-managed
  environments, the Tailscale route, LAN pairing, telemetry, feedback upload and update checks.
- **Added:** an app-owned, supervised `noli-mesh` helper with private state, a Unix ingress that
  carries the helper-asserted identity, a loopback forwarder for outgoing routes, sessions mapped
  from the Mesh identity, a `mesh` command and a Mesh panel with emoji comparison.
- **Renamed:** the built bundles say "Noli" (`scripts/lib/product-name.ts`). The source still
  spells upstream's name, the Noli wordmark component and the upstream icons under `assets/` are
  still in the tree, and they must be replaced before anything built from this branch is released.

## Build and run

```sh
pnpm install
node mesh/stage-helper.ts
source .noli-prototype/env.sh
pnpm exec vp run --filter @noli/web --filter noli --filter @noli/desktop build
node apps/server/dist/bin.mjs serve --base-dir "$PWD/.noli-prototype/envs/a" --port 3811 "$PWD"
```

Open the printed pairing URL, then Settings > Environments. `node apps/server/dist/bin.mjs mesh --help`
lists the terminal commands. The checks that the report cites are in `.noli-prototype/checks`.

## Upstream documentation

The upstream user and internals documentation is still under [docs/](./docs/README.md). Parts of
it describe features this fork removed.
