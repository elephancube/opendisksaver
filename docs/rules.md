# Writing classification rules

Rules tell OpenDiskSaver which files are _Safe to delete_ (regenerable data such as caches) or worth a _Review_. They live in `rules/windows/*.toml` and are compiled into the app. Because a wrong rule can lead a user to delete something they need, rule changes are security-sensitive and always get maintainer review (see [CONTRIBUTING.md](../CONTRIBUTING.md)).

This guide follows the loader in `crates/ods-core/src/rules/` (`mod.rs`, `pattern.rs`). If this page and the loader disagree, the loader is right; please fix the page.

## What rules can and cannot do

- A rule only assigns **Safe to delete** or **Review** to a path. It never deletes anything by itself.
- Rules are consulted _after_ the safety checks. The built-in system denylist (Windows folders, the Recycle Bin, `System Volume Information`, paging files, other users' profiles, and so on) and sync-folder and cloud-file handling decide first, and those items are always _Keep_. A rule cannot override them, so you do not need to (and must not try to) exclude them in a pattern.
- Everything you delete from the list still goes through the preview, a re-check, the Recycle Bin and the history. A rule is a suggestion, not permission to skip those steps.

## File layout

Each file is TOML with a schema version and any number of rules:

```toml
schema_version = 1

[[rule]]
id = "win.app.exampleeditor.cache"
pattern = "%LOCALAPPDATA%/ExampleEditor/{Cache,GPUCache}/**"
category = "SafeToDelete"
risk = "low"
regenerable = true
description = { en = "Example Editor page and GPU caches. The editor rebuilds them on the next start.", ja = "Example Editorのキャッシュです。次回の起動時に自動で作り直されます。" }
tests = [
  { path = "%LOCALAPPDATA%/ExampleEditor/Cache/index-1", expect = "match" },
  { path = "%LOCALAPPDATA%/ExampleEditor/GPUCache/data_0", expect = "match" },
  { path = "%LOCALAPPDATA%/ExampleEditor/settings.json", expect = "no-match" },
  { path = "%LOCALAPPDATA%/ExampleEditor/Backups/draft.txt", expect = "no-match" },
]
```

Unknown keys are rejected. `schema_version` must be `1`.

## Fields

| Field         | Required                              | Meaning                                                                                                          |
| ------------- | ------------------------------------- | ---------------------------------------------------------------------------------------------------------------- |
| `id`          | yes                                   | Unique across all rule files. Only `A-Z a-z 0-9 . _ -`. Existing ids follow `win.<area>.<name>` or `dev.<name>`. |
| `pattern`     | yes                                   | Which paths match. See below.                                                                                    |
| `category`    | yes                                   | `"SafeToDelete"` or `"Review"`.                                                                                  |
| `risk`        | yes                                   | `"low"`, `"medium"` or `"high"`: how bad a wrong deletion would be.                                              |
| `regenerable` | yes                                   | `true` if the program recreates the data by itself. The app shows this to the user.                              |
| `description` | yes                                   | `en` (required) and `ja`. Shown in the app as the reason.                                                        |
| `tests`       | no for the loader, required by review | Example paths with the expected result.                                                                          |

`category` and `risk` decide which rule wins when several match a path: `Review` beats `SafeToDelete`; within a category the higher `risk` wins; a remaining tie is broken by `id` in ascending order. Because of this, a broad `Review` rule (such as `**/node_modules/**`) keeps caches nested inside it at _Review_.

Choose them conservatively:

- `SafeToDelete` is for data the owning program rebuilds without losing user content: caches, shader caches, crash dumps, temporary files. If deleting it could lose settings, accounts, documents or history, use `Review`, or do not write the rule.
- Use `risk = "medium"` or `"high"` when deleting is annoying (slow rebuild, needs the network) or can lose work.
- Match caches, never profiles. For example, the browser rules match `Cache`, `Code Cache` and `GPUCache` folders, not cookies, history, passwords or bookmarks.

## Patterns

A pattern must be one of:

- `%VAR%/rest`: anchored at a Windows folder. Supported variables: `%LOCALAPPDATA%`, `%APPDATA%`, `%TEMP%` (or `%TMP%`), `%USERPROFILE%`, `%SYSTEMROOT%` (or `%WINDIR%`), `%PROGRAMDATA%` (or `%ALLUSERSPROFILE%`), `%PROGRAMFILES%` and `%PROGRAMFILES(X86)%`. They resolve to the real folders of the current user and PC, not to the raw environment text.
- `X:/rest`: anchored at a drive letter.
- `**/rest`: anywhere, on any drive. It needs at least one literal (non-wildcard) path component, so `**/**` is rejected.

Matching rules:

- `/` and `\` are the same, and matching is case-insensitive.
- Glob syntax: `*` and `?` match within one path component and do not cross `/`; `**` matches any number of components; `{a,b}` is a choice; `[abc]` a character class.
- A pattern that ends in `/**` matches everything below the folder.
- Not allowed: `..`; a `%` anywhere except the leading `%VAR%`; a relative pattern (`foo/**`); a drive-relative one (`C:foo`); an anchor with nothing below it (`%TEMP%`).
- If a variable cannot be resolved on a PC (for example the folder does not exist there), that rule is **disabled** on that PC, never widened. The app tells the user how many rules are inactive.

Prefer an anchored pattern over `**/`. A `**/name/**` rule matches folders of that name anywhere, including inside programs and projects you did not think of, so reserve it for names that are specific, and use `Review` unless you are sure.

## Text: English and Japanese

`description.en` is required by the loader. `description.ja` is optional for the loader but **required by the project**: a test fails if a built-in rule has no Japanese text. Write the description for an ordinary user:

- Say what the data is and who recreates it.
- Say what the user may notice after deleting it ("pages may load slightly slower once").
- Say what is _not_ covered when that is a common worry (settings, bookmarks, passwords).

Keep it to one or two sentences. The Japanese text should read naturally, not as a word-for-word translation.

## Per-rule tests

Every built-in rule needs `tests`, and the project's tests require **at least one `match` and at least one `no-match`** per rule. Each test is a literal path (no wildcards) that starts with `%VAR%/` or a drive letter, with `expect = "match"` or `"no-match"`. A test checks only whether _this rule's own pattern_ matches, ignoring other rules and the denylist.

Write negative tests for the things people could confuse with the target: the program's settings file, user content next to the cache, and a similarly named folder. These are the tests that protect users.

Tests run against a mock PC (`crates/ods-core/src/rules/tests.rs`) that resolves `%LOCALAPPDATA%`, `%APPDATA%`, `%TEMP%`, `%USERPROFILE%`, `%SYSTEMROOT%` and `%PROGRAMDATA%` and the drives `C:` and `D:`. A rule or test that uses `%PROGRAMFILES%` or another variable needs the mock extended in the same pull request.

## Adding a rule

1. Add the `[[rule]]` to the matching file in `rules/windows/` (`browsers.toml`, `system-temp.toml`, `dev-tools.toml` or `apps.toml`).
2. If you create a **new file**, also add it to the `builtin::WINDOWS` list at the bottom of `crates/ods-core/src/rules/mod.rs` (and update the array length). Files are compiled in, so an unlisted file is silently ignored.
3. Run the tests:

   ```sh
   cargo test -p ods-core rules
   ```

   This loads every bundled rule file, fails on any invalid or duplicate rule (the error names the file and the rule id), runs every `tests` entry, and checks that each rule has Japanese text and both kinds of test.

4. Run `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings` if you touched Rust code.

The example above (`win.app.exampleeditor.cache`) was added to `rules/windows/apps.toml`, loaded by `cargo test -p ods-core rules` with all rule tests passing, and then removed again, so it is not part of the shipped rules.

## Safety expectations for a pull request

In the pull request, explain:

- **What the pattern matches**, with a real example path from a real installation.
- **Why it is safe**: who recreates the data, and what the user loses if they are wrong.
- **What it deliberately does not match**, backed by negative tests.
- **Why that category and risk.**

Reviewers will push back on patterns that are broader than needed, on `SafeToDelete` for anything that holds user content, and on missing negative tests. When in doubt, choose `Review` with a higher risk, or leave the rule out.
