# Changelog

Both shared packages carry one version, published by a `packages-v<version>` tag. Releases, tarball hashes and provenance are recorded on the [GitHub release for the tag](https://github.com/MelonSmasher/noli/releases).

## Unreleased

- Brand: `modelIdentity()` returns a model's mark, short label (`Opus 5.5`, `Sol 6.2`) and full name; `markFor()` resolves the mark for a model, a signed-in product (Claude, Codex) or a vendor (Anthropic, OpenAI). `modelIdMarkLabel()` is removed; pass the raw id to `modelIdentity({ id })`.
- Brand: `modelMarkLabel()` gives models their product mark: `claude` for Claude models, `codex` for GPT models, `openai` only where an OpenAI API key serves them. Qwen, DeepSeek and Mistral names map to their makers on any channel.
- Brand: new `claude`, `codex`, `qwen`, `deepseek`, `mistral` and neutral `endpoint` (OpenAI-compatible or custom endpoint) marks in `PROVIDER_MARKS`, with sources and brand terms in `brand/LICENSE`.

## 0.1.0 — initial public release

- Framework-independent brand, composer, metrics, motion, radio and theme data shared by desktop and mobile clients.
- Incremental timeline and historical projections, subagent cards, turn folds, final answers, windowed work logs, live activity, search and copy helpers.
- Changed-file trees, diff hunk titles, per-turn totals and directory navigation.
- Typed forge references and approval presentation, terminal prediction and xterm rendering helpers.
- Strict pairing comparison codes mapped to the Matrix SAS emoji table, with third-party attribution and bundled notices.
- Companion contracts package with generated protocol types, schema hashes, capability declarations and pairing-hint decoding.
