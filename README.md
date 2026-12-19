# OpenDiskSaver

English | [日本語](README.ja.md)

OpenDiskSaver is an open-source disk space tool for Windows. It shows what is using your drive and helps you free space without guessing: every item gets a verdict with a reason, and every change is previewed, recorded, and undoable where Windows allows it.

> **Status:** the features below are implemented, but no release has been published yet. The first release is being prepared. Until then you can build the app yourself (see [Building](#building)).

## What it does

- **Scans a drive** with a standard scan (no administrator rights needed), or with a fast scan that reads the NTFS Master File Table directly. Results appear as a folder tree and a treemap.
- **Classifies items** as _Can be online-only_, _Safe to delete_, _Review_, _Keep_, or _Unclassified_, and shows why. Windows system areas are always _Keep_.
- **Moves files to the Recycle Bin** after a preview. Nothing is deleted permanently unless you opt in for that one operation.
- **Makes cloud files online-only** (OneDrive) so the space is freed while the files stay in the cloud. Dropbox is advice only; Google Drive and sync folders unknown to Windows are never touched.
- **Finds duplicate files** and removes the extra copies (Recycle Bin) or replaces them with hard links, with strict safeguards.
- **Keeps a history** of every operation, with undo where possible and CSV export.
- **Ask AI** (optional) opens your browser with a question about an item. You see and can edit the question first.

The interface is available in English and Japanese. See the [user guide](docs/user-guide.md) for details.

## Download and install

Download only from this repository's [GitHub Releases](https://github.com/elephancube/opendisksaver/releases) page, once the first release is there.

- **Installer** (`OpenDiskSaver_<version>_x64-setup.exe`): recommended. It installs for all users under `Program Files` and needs administrator rights once.
- **Portable** (`OpenDiskSaver_<version>_x64-portable.zip`): unzip and run `opendisksaver.exe`. See the helper note below.

The first releases are not code-signed, so Windows may show "Windows protected your PC" (SmartScreen) and an unknown publisher in the administrator prompt. Before running a download, check it against `SHA256SUMS.txt` from the same release:

```powershell
Get-FileHash .\OpenDiskSaver_<version>_x64-setup.exe -Algorithm SHA256
```

The user guide explains this in full, including the optional `gh attestation verify` check.

Requires Windows 10 or 11 with the Microsoft Edge WebView2 Runtime. macOS support is planned for later.

## First steps

1. Start the app, pick a drive on the **Scan** screen, and choose **Start scan**. **Fast scan (administrator)** is available for NTFS drives.
2. Look through **Results** by verdict, in the folder tree, and in the treemap.
3. Select items, check the preview, then run. Consider turning on **Dry run** in Settings first: it records what would happen without changing any file.
4. Use **History** to review operations and undo them.

## Safety

- Actions go through select, preview, re-check right before running, then execute and record. A file that changed since the scan is skipped.
- Windows system folders and similar locations are protected by a built-in list that rules cannot override.
- Files in sync folders are never deleted, because that would delete them from the cloud too.
- Scanning never downloads cloud files.
- Space freed by the Recycle Bin only appears after you empty the Recycle Bin.

Undo has limits; see the user guide.

## Privacy

OpenDiskSaver itself makes no network connections and sends no telemetry. The installer may download the WebView2 Runtime if it is missing. See [PRIVACY.md](PRIVACY.md).

## Installing and the fast-scan helper

The fast scan reads the NTFS Master File Table through a separate helper, `ods-mft-helper.exe`, which asks for administrator permission (UAC) each time it is started. The main app never runs elevated; the helper only reads the volume and sends records back over a private named pipe.

Because the helper runs with administrator rights, it must live somewhere a standard user cannot write to, otherwise another program could replace it before it is elevated. For that reason:

- **Use the installer.** It installs per machine (`Program Files`), where only administrators can change files.
- **The portable build is less safe for the fast scan.** If you unpack it into a folder you can write to, any program running as you could swap the helper. In that case the app refuses to run the helper as administrator and uses the standard scan instead. Unpack into a folder protected like `Program Files` to use the fast scan, or accept the standard scan.

## Building

Prerequisites: Rust 1.97, Node 24, pnpm.

```sh
pnpm install
pnpm tauri dev          # development window (also builds the helper)
pnpm tauri build        # release build with the NSIS installer
pnpm build:portable     # portable zip, after pnpm tauri build
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for tests and checks.

## Contributing and security

See [CONTRIBUTING.md](CONTRIBUTING.md), [docs/rules.md](docs/rules.md) (adding classification rules), [SECURITY.md](SECURITY.md), and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

## License

[MIT](LICENSE)
