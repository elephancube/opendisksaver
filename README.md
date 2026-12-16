# OpenDiskSaver

OpenDiskSaver is an open-source disk space analyzer that helps you free up space safely.

> **Status: pre-alpha, in development.** There is no release yet, and everything described here is planned behavior that may change.

## What it aims to do

- **Fast scanning.** On NTFS volumes it reads the Master File Table (MFT) directly for very fast scans, with an ordinary directory walk as the fallback when administrator rights are not available.
- **Free space without deleting first.** For files synced with cloud services (such as OneDrive, Dropbox, Google Drive), it suggests making them online-only, so the space is freed while the files stay available in the cloud.
- **Classification.** Each item is classified (for example safe to delete, needs review, or keep) using a rule set, and the reason is shown to you.
- **Duplicate files.** Find duplicates and handle them by moving extras to the Recycle Bin or replacing them with hard links.
- **Safe batch actions.** Actions go to the Recycle Bin by default, are previewed before they run, are re-checked just before execution, and are recorded in a journal so they can be reviewed and, where possible, undone.
- **Ask AI.** Optionally open an AI chat in your browser with a question about a file. You can see and edit the question before anything is opened.

The user interface is bilingual (English and Japanese).

## Platforms

Windows 10/11 comes first. macOS support is planned for later.

## Planned stack

Rust, [Tauri 2](https://tauri.app/), and Svelte with TypeScript.

## Privacy

OpenDiskSaver does not communicate over the network and sends no telemetry. See [PRIVACY.md](PRIVACY.md).

## Building

Run `pnpm tauri dev` for a development window and `pnpm tauri build` for the NSIS installer. Both also build `ods-mft-helper.exe` (`pnpm build:helper`) and place it next to `opendisksaver.exe` (the installer ships it there). Prerequisites:

- Rust 1.97
- Node 24
- pnpm

## Installing and the fast-scan helper

The fast scan reads the NTFS Master File Table through a separate helper, `ods-mft-helper.exe`, which asks for administrator permission (UAC) each time it is started. The main app never runs elevated; the helper only reads the volume and sends records back over a private named pipe.

Because the helper runs with administrator rights, it must live somewhere a standard user cannot write to, otherwise another program could replace it before it is elevated. For that reason:

- **Use the installer.** It installs per machine (`Program Files`), where only administrators can change files. Installing needs administrator rights once.
- **The portable build is less safe.** If you unpack the app into a folder you can write to, any program running as you could swap the helper. Use the portable build only from a folder protected like `Program Files`, or skip the fast scan (the standard scan works without administrator rights).

## Contributing and security

See [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md), and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

## License

[MIT](LICENSE)
