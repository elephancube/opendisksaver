# Security Policy

## Reporting a vulnerability

Please use GitHub private vulnerability reporting: open the repository's **Security** tab and choose **Report a vulnerability**. Do not open a public issue for security problems, and do not send reports by email.

## Supported versions

No release has been published yet, so only the latest `main` branch is supported. Once releases exist, the latest release will be supported as well.

## Scope

In scope:

- **Data-loss bugs.** Any case where an action deletes, replaces, or modifies something it should not, such as a protected, pinned, unsynced, or changed-since-scan file, is treated as a security issue.
- **The elevated MFT helper and its named pipe.** The helper runs with administrator rights and only reads the volume. Flaws that let another process impersonate the app, hijack the pipe, or make the helper do more than read are in scope.
- **Rule files as a deletion vector.** Rule files decide what the app may suggest deleting. A rule or rule-handling flaw that causes unsafe deletions is in scope.

## Known risks

### Portable builds

The fast scan starts the elevated helper, `ods-mft-helper.exe`. In a portable (non-installer) build the helper sits next to the app, possibly in a folder the user can write to, where a malicious program could replace it before it is elevated. Release builds check the helper's location and refuse to run it as administrator from a folder a standard user can change; the app then uses the standard scan. The installer build, which installs under `Program Files`, is recommended for the fast scan.

### Unsigned releases

The first releases are not code-signed, so Windows may show a SmartScreen warning and an unknown publisher. Each release lists SHA-256 checksums (`SHA256SUMS.txt`); verify downloads against them and download only from this repository's GitHub Releases. Do not disable Windows security features or install certificates to get around the warning.
