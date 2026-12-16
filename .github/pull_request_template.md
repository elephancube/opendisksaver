## Summary

<!-- What does this PR change, and why? Link related issues with "Closes #123". -->

## Type of change

- [ ] Bug fix
- [ ] New feature
- [ ] Rule update (`/rules/`)
- [ ] Refactor / internal change (no behavior change)
- [ ] Documentation only
- [ ] Build, CI, or dependency update

## Checklist

- [ ] Tests pass (`cargo test` and the frontend test suite)
- [ ] Lints pass (`cargo clippy` and `cargo fmt --check`, plus the frontend lint)
- [ ] UI strings are updated in both `en.json` and `ja.json`
- [ ] No GPL code has been copied into this project (code written from scratch or from permissively licensed sources only)
- [ ] Documentation is updated where behavior changed

## Safety checklist

<!-- Complete this section if the change touches file actions: Recycle Bin, online-only files, or hardlink replacement. Otherwise, write "N/A". -->

- [ ] The denylist is respected. Protected paths cannot be acted on, including through symlinks and junctions.
- [ ] Target files are re-validated immediately before the action (existence, size, identity, and scan timestamp), not only when the scan ran.
- [ ] The action is written to the journal before it is performed, so it can be audited or recovered.
- [ ] The preview shows the exact effect of the action (what is removed, moved, or replaced, and how much space is freed) before the user confirms.
- [ ] Tests cover the new or changed action, including the failure and denylist cases.

<!-- Safety-critical reviewers: the paths /rules/, /crates/ods-core/src/deny*, /crates/ods-core/src/pipeline*, and /crates/ods-win/ require maintainer review (see CODEOWNERS). -->
