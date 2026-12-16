# Security Policy

## Reporting a vulnerability

Please use GitHub private vulnerability reporting: open the repository's **Security** tab and choose **Report a vulnerability**. Do not open a public issue for security problems, and do not send reports by email.

## Supported versions

OpenDiskSaver is pre-release. Only the latest `main` branch is supported.

## Scope

In scope:

- **Data-loss bugs.** Any case where an action deletes, replaces, or modifies something it should not, such as a protected, pinned, unsynced, or changed-since-scan file, is treated as a security issue.
- **The elevated MFT helper and its named pipe.** The helper runs with administrator rights and only reads the volume. Flaws that let another process impersonate the app, hijack the pipe, or make the helper do more than read are in scope.
- **Rule files as a deletion vector.** Rule files decide what the app may suggest deleting. A rule or rule-handling flaw that causes unsafe deletions is in scope.

## Known risk: portable builds

In a portable (non-installer) build, the elevated helper sits in a folder the user can write to. A malicious program could replace it before it is elevated. The installer build, which installs under `Program Files`, is recommended.
