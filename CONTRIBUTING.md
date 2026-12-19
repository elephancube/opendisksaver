# Contributing to OpenDiskSaver

Thank you for your interest. OpenDiskSaver is under active development and has no release yet, so the structure and tooling may still change. Please open an issue to discuss larger changes before starting work.

## Language

Code, comments, commit messages, issues, and pull requests should be written in English.

## Licensing rules

OpenDiskSaver is MIT-licensed. **Do not copy code from GPL-licensed projects** (for example Czkawka) or from any source whose license is incompatible with MIT. Reading such projects for ideas is fine; copying or closely translating their code is not. Dependencies are audited for license compatibility, so check before adding a new one. `THIRD_PARTY_NOTICES.md` is generated: after changing Rust or npm dependencies run `pnpm notices` (needs `cargo install cargo-about --locked --features cli`) and commit the result; CI fails if it is stale.

## Rule files (`rules/`)

Rule files decide what the app may suggest deleting, so they are treated as security-sensitive changes:

- The format, matching rules and a worked example are in [docs/rules.md](docs/rules.md). Validate with `cargo test -p ods-core rules`.
- Pull requests that touch `rules/` require review by a maintainer.
- Explain why each rule is safe, and what it matches.
- Rule descriptions need both English and Japanese text.

## User-facing strings

All UI strings must be added to both `en.json` and `ja.json`. A string present in only one catalog will fail checks.

## Safety-critical areas

Code that decides what can be acted on (deny lists, classification, the action pipeline, the journal, cloud-state checks, the elevated MFT helper) gets extra review. Changes there need tests, including negative cases showing that protected items are never acted on.

## Before opening a pull request

Run these from the repository root and make sure they pass. CI runs the same checks. `pnpm build` must run before any cargo build of the app crate, because the Tauri build embeds `app/dist`.

```sh
pnpm install
pnpm build

cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

pnpm lint
pnpm typecheck
pnpm format:check          # `pnpm format` fixes formatting
pnpm test                  # vitest
pnpm i18n:check            # en.json and ja.json have the same keys and placeholders
pnpm licenses:check
pnpm notices:check

cargo deny check           # needs: cargo install cargo-deny --locked
```

To run a single test: `cargo test -p <crate> <test name>`, or `pnpm --dir app exec vitest run <file> -t "<name>"`. After changing types exchanged with the UI, regenerate the TypeScript bindings with `cargo test -p ods-core -p opendisksaver export_bindings` and commit the result. `pnpm tauri dev` opens a development window.

### End-to-end test

`pnpm e2e` drives the real app through `tauri-driver` and WebdriverIO. It needs a **scratch volume**, because the app scans whole drives and the test creates a small fixture folder on one. Either:

- run it from an **elevated** shell, and it creates, formats and removes a small VHDX with `diskpart`; or
- set `ODS_E2E_DRIVE` to an existing non-system scratch drive such as `X:`.

The system drive is always refused, and the test only touches its own temporary profile and fixture folder (the app starts with dry run on). See `app/e2e/lib/sandbox.mjs`. You also need:

- the e2e build: `pnpm e2e:build` (builds into `target/e2e`);
- `tauri-driver` on the `PATH` (`cargo install tauri-driver --locked`);
- `msedgedriver.exe` matching your installed WebView2 Runtime, in `app/e2e/.drivers/edgedriver` or pointed to by `ODS_E2E_EDGEDRIVER`;
- no running `opendisksaver.exe`.

CI also runs this test on a Windows runner. Run it locally when you change the UI flow.

## Code of conduct

By participating you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md). To report a vulnerability, follow [SECURITY.md](SECURITY.md) instead of opening a public issue.
