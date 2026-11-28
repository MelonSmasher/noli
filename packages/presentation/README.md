# @melonsmasher/noli-presentation

Framework-independent presentation logic and brand data shared by the Noli desktop app (from source, through `workspace:*`) and Noli Mobile (exact published versions from npmjs.org). Code here passes `bun packages/scripts/boundary.ts`: no Svelte, Tauri, DOM, Node or Bun APIs. See the repository README for building, checking and publishing; changes are listed in [CHANGELOG.md](CHANGELOG.md).

## Installation

```sh
npm install @melonsmasher/noli-presentation@0.1.0
```

Published publicly on npmjs.org; no registry configuration or token is needed.

## Pairing comparison (`./pairing`)

`comparisonEmoji(code)` turns Mesh Core's pairing comparison code, the lowercase `xxxx-xxxx-xxxx-xxxx` display of 64 TLS-exporter bits, into the 11 emoji both devices show. Read big-endian, the bits are ten 6-bit indices and a final 4-bit index into `SAS_EMOJI`, so every bit is kept. Each result carries the emoji and its English name; show the names too, since some systems lack a colour emoji font. Anything other than the exact lowercase form throws, so a malformed code never looks comparable. The code itself can also be shown as an alternative.

`src/__fixtures__/pairing/comparison-vectors.json` holds the table and the expected indices for a set of codes. This package's tests and `noli-server`'s `mesh_comparison` tests both read it, so the TypeScript and Rust mappings cannot drift apart.

### Attribution

`SAS_EMOJI` is the Short Authentication String emoji table from the [Matrix specification](https://github.com/matrix-org/matrix-spec) (`data-definitions/sas-emoji.json` at commit `7aaeac07608f97942eff88634a56b630a745ce56`), the list Element and other Matrix clients show. The Matrix specification is licensed under the [Apache License 2.0](https://www.apache.org/licenses/LICENSE-2.0); Noli keeps each entry's number, emoji and English description and leaves out the translations. The licence text is in `src/pairing/LICENSE` and the built package's `THIRD_PARTY_NOTICES`.

## Work log (`./timeline`)

`workLog`, `summarizeWorkGroup` and `liveActivity` follow T3 Code's timeline. Shell commands are named by `src/timeline/command-label/command-label.ts`, a verbatim copy of T3 Code's `packages/client-runtime/src/work-log/commandLabel.ts` at commit `defb7e6e` (without its PowerShell highlighting helpers), with T3's own tests beside it. T3 Code is licensed under the MIT License, Copyright (c) 2026 T3 Tools Inc.; the text is in `src/timeline/command-label/LICENSE` and the built package's `THIRD_PARTY_NOTICES`. Update the copy from upstream rather than editing it.
