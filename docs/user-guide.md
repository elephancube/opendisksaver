# OpenDiskSaver user guide

English | [日本語](user-guide.ja.md)

This guide is for people who just want to free up disk space on Windows. Button and screen names appear in **bold**, as they do in the English interface. The Japanese interface uses the names in the [Japanese guide](user-guide.ja.md).

Contents: [Install](#install) · [Scan](#scan) · [Read the results](#read-the-results) · [Dry run](#dry-run) · [Move files to the Recycle Bin](#move-files-to-the-recycle-bin) · [Online-only files](#online-only-files-and-cloud-services) · [Duplicates and hard links](#duplicate-files-and-hard-links) · [Ask AI](#ask-ai) · [History and undo](#history-and-undo) · [Settings](#settings) · [Where data is stored](#where-your-data-is-stored) · [Uninstall](#uninstall-and-remove-your-data) · [Troubleshooting](#troubleshooting)

## Install

Download only from this repository's **GitHub Releases** page: <https://github.com/elephancube/opendisksaver/releases>. Do not use copies from other sites.

There are two downloads.

| File                                       | What it is                                                        |
| ------------------------------------------ | ----------------------------------------------------------------- |
| `OpenDiskSaver_<version>_x64-setup.exe`    | The installer. Recommended.                                       |
| `OpenDiskSaver_<version>_x64-portable.zip` | Unzip anywhere and run `opendisksaver.exe`. Nothing is installed. |

**Installer.** It installs for all users under `Program Files` and asks for administrator permission once. The app needs the Microsoft Edge WebView2 Runtime, which is part of Windows 11 and current Windows 10; if it is missing, the installer downloads it (this is the only network use of the installer).

**Portable.** The portable build does not install WebView2, and it has one limit. The fast scan runs a helper program as administrator, and the app refuses to do that when the helper sits in a folder your account can write to, because another program could have replaced it. In that case the app uses the standard scan and says so. To use the fast scan from the portable build, unzip it into a folder only administrators can change, such as a folder under `C:\Program Files`. Otherwise use the installer.

### Before you run it: the SmartScreen warning

The first releases are **not code-signed**. For that reason:

- Windows may show **"Windows protected your PC"** (SmartScreen) when you start the installer or the app.
- The administrator prompts (the installer, and the fast scan) show an **unknown publisher**.

This is expected for unsigned software, but it also means Windows cannot vouch for the file. So check the download yourself before running it.

1. Download the installer or zip **and** `SHA256SUMS.txt` from the same release page.
2. In PowerShell, compute the file's hash:

   ```powershell
   Get-FileHash .\OpenDiskSaver_<version>_x64-setup.exe -Algorithm SHA256
   ```

3. Compare the `Hash` value with the line for that file name in `SHA256SUMS.txt`. They must be identical. If they differ, delete the file and do not run it.
4. Optional: if you have the [GitHub CLI](https://cli.github.com/), you can also check the build provenance:

   ```powershell
   gh attestation verify .\OpenDiskSaver_<version>_x64-setup.exe --repo elephancube/opendisksaver
   ```

If the hash matches and you got the file from this repository's Releases page, you can continue past the SmartScreen screen with **More info**, then **Run anyway**. Do not turn off Windows security features and do not install any certificate to make a warning go away; OpenDiskSaver does not need either.

## Scan

Open the **Scan** screen, select a drive, and start a scan. The app scans whole drives.

- **Start scan** is the standard scan. It needs no administrator rights and works on any drive. The header shows **Standard scan** and **Standard user**.
- **Fast scan (administrator)** reads the NTFS file table directly and is much faster. It is available for NTFS drives only. Windows shows an administrator prompt (UAC); the app itself keeps running as a normal user, and only a small helper program is elevated. While it runs, the header shows **Fast scan (MFT)**.

If you decline the prompt, or the helper cannot be used, the app falls back to the standard scan and tells you why: permission not granted, helper not found, helper in a folder your account can change, the fast scan failed, or the drive cannot be read this way.

You can **Cancel** a scan. Some drives are not scanned at all: a locked drive (for example by BitLocker) is shown as **Locked**, and Google Drive's virtual drive is listed as **Cloud drive (not scanned)** because scanning it would fetch file lists from the cloud.

The scan only reads names, sizes, dates and attributes. It never reads file contents and never downloads cloud files. On drives with a very large number of items (several million) the app cannot keep every file in memory; it then shows folder totals only, and file-level verdicts, duplicates and actions are unavailable for that scan.

## Read the results

After a scan the **Results** screen opens.

**Summary.** At the top, the app estimates how much you could free by deleting what is safe to delete, and offers the next steps: safe-to-delete rules, duplicates, and items to review. The estimate uses sizes on disk; the exact figure is shown in the preview before anything changes. It also shows what was skipped (for example, folders you cannot read).

**Verdicts.** Every item gets one of five verdicts, with a reason you can see:

| Verdict                | Meaning                                                                                                                                                                                |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Can be online-only** | A cloud file in a supported sync folder that could be freed without deleting it.                                                                                                       |
| **Safe to delete**     | Temporary data or a cache that programs rebuild. Matched by a rule.                                                                                                                    |
| **Review**             | Probably removable, but look first. Either matched by a rule, or old and large (by default not modified for 365 days and at least 1 GiB of actual disk usage; changeable in Settings). |
| **Keep**               | Never changed by this app: protected system areas, sync folders, and cloud files that are pinned, unsynced or already online-only.                                                     |
| **Unclassified**       | Nothing applies. The app does not suggest anything.                                                                                                                                    |

The order of checks is fixed: protected system locations come first, then sync folders and cloud state, then rules, then the old-and-large condition. A protected item can never become "Safe to delete".

**Folder tree and treemap.** The folder tree lists folders by size. The treemap draws the same data as rectangles whose area is proportional to size; the color legend explains the colors. The **Size** switch chooses between **Logical size** (what a file claims to be) and **Actual disk usage** (what it takes on the drive). They differ for compressed, sparse and online-only files, and for hard links. Explorer's figures may therefore differ from yours.

**Moving around.** Use **Back** (Alt+Left) and **Up** (Alt+Up, or Backspace) to move between folders. Right-click an item and choose **Open in Explorer** to see it in Windows Explorer.

## Dry run

The header shows **Dry run: ON** or **Dry run: OFF**; click it to open Settings.

With dry run on, the app does everything except change files: it builds previews, writes the history, and reports what would have happened, but no file is deleted, replaced or unpinned. A new installation starts with dry run **off**. If you are unsure, turn it on, try a cleanup, and read the result in **History** first. The setting is **Record what would happen without changing any files**.

## Move files to the Recycle Bin

1. Select items in the folder tree (the check boxes), or select all files of a rule, then choose **Move to Recycle Bin…**.
2. Read the preview. It lists the items, what is left out and why, warnings, and the state of the Recycle Bin on each drive. Nothing has changed yet.
3. Choose **Move to Recycle Bin** (or **Run (dry run)** in a dry run).

Things to know:

- **Space is freed only after you empty the Recycle Bin.** Moving a file there does not free disk space. The result screen reminds you.
- Just before running, the app checks each item again. Anything that changed since the scan (size, modified time, replaced by another file, became a link or a cloud file) is skipped, and so is anything protected.
- Items in sync folders are excluded, because deleting there also deletes from the cloud.
- Some items cannot go to the Recycle Bin: files on network or removable drives, drives without a Recycle Bin, drives set to delete immediately, or items larger than what the bin can hold. They are skipped unless you tick **Permanently delete the N items that cannot go to the Recycle Bin**. That choice applies to this one operation only, is never remembered, and cannot be undone.
- Large operations need a typed confirmation. By default that is more than 1000 files or more than 10 GiB (changeable in Settings): you type the number of files shown.
- A file with other names (hard links) frees no space when one name is removed, so it counts as 0 in the estimate.

## Online-only files and cloud services

"Online-only" means the file stays in your cloud storage and in its folder, but its local copy is removed. Opening it downloads it again. It frees space without deleting anything from the cloud.

- **OneDrive: supported.** Choose **Make online-only…**, or use the **Space you can free without deleting** suggestion on a sync folder (you can limit it to files not used for a given time). Check the preview, then run. OneDrive frees the space shortly afterwards, not instantly; the app checks the files (without opening them) for a few minutes and shows what was freed, what is pending and what will not be freed. Files open in another program are freed after they are closed.
- Files you set to **Always keep on this device** are left alone unless you tick the option to include them for this operation.
- Files that are not yet synced, are excluded from sync, or are already online-only are left alone.
- **Dropbox: advice only.** Dropbox undoes online-only settings made by other programs, so this app does not change Dropbox files. It shows how much space is involved and points you to Dropbox's own command: in Explorer, right-click the Dropbox folder (or files) and choose **Make online-only**.
- **Google Drive: not touched.** Google Drive's virtual drive is not scanned. If Google Drive mirrors a folder to your disk, that folder is treated as protected, and the app only suggests switching to streaming (after uploads finish).
- **Sync folders that Windows does not know about** (older Dropbox sync, mirrored folders, other services) are treated as protected: shown, never changed.

To undo, open **History** and choose the undo for that operation. The files return to their previous state; files that were set to **Always keep on this device** are downloaded again, using that much space.

## Duplicate files and hard links

In the results summary choose **Find duplicates…**. The search starts by itself. It first groups files by size, then compares the start and end of the files, then compares whole files. It reads file contents on your drive, but never reads or downloads cloud files that are not on the device. Files smaller than the minimum size (1 MiB by default, **Ignore files smaller than** in Settings) are ignored, as are empty files, protected locations, sync folders, links and cloud files.

For each group you choose which copy to keep: **Oldest**, **Newest**, **Shortest path**, or **I choose** (then only groups where you picked a copy are processed). One copy of every group always stays.

Then choose one of two actions. Both show a preview first:

- **Move duplicates to Recycle Bin…** Same rules and limits as above; space is freed after emptying the Recycle Bin.
- **Replace with hardlinks…** Each duplicate becomes a second name for the kept file, so the content is stored once and every file name still works. The replaced copy goes to the Recycle Bin. Read the warnings before continuing:
  - The files now share one copy: editing one changes all of them.
  - Some apps save by writing a new file; the link then breaks and the space is used again.
  - Some backup tools copy each name separately, so a backup may still contain every copy.
  - Each replaced file takes the kept file's attributes (such as read-only or hidden) and dates.
  - Space is freed only after emptying the Recycle Bin.

Hard link replacement is limited by strict safeguards: both files must be on the same NTFS drive, not in a sync folder, without extra names, encryption, links or alternate data streams, and with the same owner and permissions. Right before each file is replaced, both files are compared byte by byte; anything that changed is skipped. You must tick a box to confirm you read the warnings. You can undo with **Make independent** in History, as long as the original is still in the Recycle Bin.

## Ask AI

**Ask AI** helps when you do not know what a file or folder is. It is optional.

- The first time, the app explains what is sent and asks for your consent.
- The app does not call any AI service. It copies a question to the clipboard and opens your browser at the AI service you choose, with the question in the link. The browser and the AI service handle the rest.
- You see the whole question first and can edit it. It contains: the name, the location (unless you choose **Send only the file name (no location)**), the size, this app's assessment, the matching rule, and the text "OS: Windows". File contents are never included.
- Your Windows user name in paths is replaced (`C:\Users\<name>` becomes `%USERPROFILE%`), network host names are replaced with `<host>`, and e-mail addresses with `<email>`. Check the text anyway before you send it.
- The question is limited to 2000 characters. If it is too long for a link, it is only copied to the clipboard and the AI opens empty; paste it into the input box.
- The services are ChatGPT, Claude and Google AI Mode by default. In Settings you can add, remove or restore services. A link must start with `https://` and contain `{query}`, where the question goes. The services do not guarantee these links; they may stop working.

AI answers are only a reference. The app's verdicts come from its own rules.

## History and undo

Open **History** to see every operation: what was done, how many items and how much, and the result of each item. Operations are recorded before they run, so an interrupted operation is shown and, on the next start, the app tells you if one did not finish. You can export one operation or all of them as CSV (saved in your Downloads folder under a new name).

**Undo has limits:**

- **Recycle Bin:** undo puts items back from the Recycle Bin to their original location. It does not work once the Recycle Bin has been emptied or the item was removed from it, and it never overwrites a file that now exists at the original location.
- **Permanent deletion** cannot be undone. Items that Windows deleted instead of moving to the Recycle Bin cannot be restored either.
- **Online-only:** undo sets the previous state again; files you had set to **Always keep on this device** are downloaded again.
- **Hard links:** **Make independent** restores the original from the Recycle Bin; it is refused if the shared file was changed afterwards or the original is gone.
- **Dry runs** change nothing, so there is nothing to undo.
- History is kept for 90 days by default; older records are deleted, and their operations can no longer be undone from the app.

If a hard link replacement was interrupted, the app finishes or rolls it back at the next start, or when you choose **Check interrupted replacements**.

## Settings

Open **Settings** from the header. **Save** stores the changes and closes the window; **Cancel** discards them; **Reset to defaults** restores the values below.

| Setting                                                            | Default                                 |
| ------------------------------------------------------------------ | --------------------------------------- |
| **Language**                                                       | System default (also English, Japanese) |
| **Review condition**: not modified for at least / size of at least | 365 days / 1 GiB                        |
| **Bulk operation confirmation**: more than / or larger than        | 1000 items / 10 GiB                     |
| **Duplicate files**: ignore files smaller than                     | 1 MiB                                   |
| **Dry run**                                                        | Off                                     |
| **History**: keep history for                                      | 90 days                                 |
| **Online-only follow-up**: check whether space was freed for       | 5 minutes                               |
| **Ask AI**: services, and send only the file name by default       | ChatGPT, Claude, Google AI Mode; off    |

## Where your data is stored

Everything stays on your computer. The app itself makes no network connections and sends no telemetry (see [PRIVACY.md](../PRIVACY.md)).

| Data                    | Location                                          |
| ----------------------- | ------------------------------------------------- |
| Settings                | `%APPDATA%\OpenDiskSaver\settings.json`           |
| History (journal)       | `%LOCALAPPDATA%\OpenDiskSaver\journal\`           |
| Logs                    | `%LOCALAPPDATA%\OpenDiskSaver\logs\`              |
| Display data (WebView2) | `%LOCALAPPDATA%\jp.co.elephancube.opendisksaver\` |

The same locations are used by the installer and the portable version.

## Uninstall and remove your data

- **Installer version:** use **Settings > Apps > Installed apps** in Windows and uninstall OpenDiskSaver.
- **Portable version:** delete the folder you unzipped.

Your settings, history and logs are kept by default. With the installer version, tick the option to delete the application data in the uninstaller to remove them too. To remove them by hand, delete the `OpenDiskSaver` folders under `%APPDATA%` and `%LOCALAPPDATA%`, and the folder `%LOCALAPPDATA%\jp.co.elephancube.opendisksaver`. Deleting the history also removes the ability to undo past operations.

## Troubleshooting

- **The fast scan does not start; the standard scan runs instead.** You declined the administrator prompt, the drive is not NTFS, or (portable build) the app is in a folder your account can write to. Install with the installer, or unzip into a protected folder.
- **A drive shows "Locked" or "Cloud drive (not scanned)".** A BitLocker-locked drive must be unlocked first. Google Drive's virtual drive is never scanned.
- **Only folder totals are shown.** The drive has too many items to keep every file in memory. Files cannot be acted on in that scan.
- **Sizes differ from Explorer.** Switch **Size** between **Logical size** and **Actual disk usage**.
- **"The scan result is out of date. Please scan again."** Scan again; a preview or duplicate result refers to an older scan.
- **Actions are disabled, "the history (journal) could not be opened".** The app refuses to change files it cannot record. Check that `%LOCALAPPDATA%\OpenDiskSaver\journal` is writable.
- **Running is disabled because sync-folder detection was incomplete.** Some sync folders could not be detected, so files in them would not be protected. Dry runs still work.
- **The app does not start.** Check that the WebView2 Runtime is installed, and that OpenDiskSaver is not already running (only one copy can run).
- **Free space did not grow after moving files.** Empty the Recycle Bin. For online-only files, wait for the cloud service.

To report a problem, open an issue on GitHub. For security problems, follow [SECURITY.md](../SECURITY.md) instead.
