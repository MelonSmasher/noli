# Noli

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/noli-wordmark-evergruv-dark.svg" />
  <img src="assets/brand/noli-wordmark-evergruv-light.svg" alt="Noli" height="64" />
</picture>

A desktop and web control surface for coding agents, run across your own machines.

Noli runs agent threads per project with live, structured activity: turns, tool calls, questions, subagents, terminals and diffs. It manages three agent harnesses, Claude Code, Codex and Antigravity: it installs each client, owns its home and settings, and supplies its sign-in. Noli Mesh connects your own machines privately, so the desktop app can drive agents on any of them.

**Status:** in development on `staging`, which replaces `main` at the cut-over. Nothing here is released yet; the current release of Noli is built from `main`.

Noli is based on the MIT-licensed source of T3 Code. It is unofficial and is not affiliated with, endorsed by or maintained by T3 Tools, Inc. See [LICENSE](./LICENSE) and [NOTICE](./NOTICE).

## Systems

macOS (Apple silicon and Intel), Linux (x86-64 and ARM) and Windows (x86-64 and ARM), each as a desktop app and as a [headless server](./docs/headless.md). Not every system is tested by hand before a release, so support is best effort: please [report](https://github.com/MelonSmasher/noli/issues) what breaks.

## Build and run from source

```sh
pnpm install
node mesh/stage-helper.ts      # fetches and verifies the pinned Mesh helper
pnpm exec vp run build
node apps/server/dist/bin.mjs serve --base-dir <a folder of your own>
```

`node apps/server/dist/bin.mjs --help` lists the commands. Development notes are in [docs/operations/00_development.md](./docs/operations/00_development.md) and [AGENTS.md](./AGENTS.md).
