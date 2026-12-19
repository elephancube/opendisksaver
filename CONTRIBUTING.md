# Contributing to OpenDiskSaver

Thank you for your interest. OpenDiskSaver is in pre-alpha, so the structure and tooling are still settling. Please open an issue to discuss larger changes before starting work.

## Language

Code, comments, commit messages, issues, and pull requests should be written in English.

## Licensing rules

OpenDiskSaver is MIT-licensed. **Do not copy code from GPL-licensed projects** (for example Czkawka) or from any source whose license is incompatible with MIT. Reading such projects for ideas is fine; copying or closely translating their code is not. Dependencies are audited for license compatibility, so check before adding a new one. `THIRD_PARTY_NOTICES.md` is generated: after changing Rust or npm dependencies run `pnpm notices` (needs `cargo install cargo-about --locked --features cli`) and commit the result; CI fails if it is stale.

## Rule files (`rules/`)

Rule files decide what the app may suggest deleting, so they are treated as security-sensitive changes:

- Pull requests that touch `rules/` require review by a maintainer.
- Explain why each rule is safe, and what it matches.
- Rule descriptions need both English and Japanese text.

## User-facing strings

All UI strings must be added to both `en.json` and `ja.json`. A string present in only one catalog will fail checks.

## Safety-critical areas

Code that decides what can be acted on (deny lists, classification, the action pipeline, the journal, cloud-state checks, the elevated MFT helper) gets extra review. Changes there need tests, including negative cases showing that protected items are never acted on.

## Before opening a pull request

Run the project's tests and lints locally and make sure they pass. The exact commands are to be documented once the project skeleton lands.

## Code of conduct

By participating you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md). To report a vulnerability, follow [SECURITY.md](SECURITY.md) instead of opening a public issue.
