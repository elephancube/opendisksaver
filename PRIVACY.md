# Privacy

## Network and telemetry

In v1.0, OpenDiskSaver itself makes no network connections. It sends no telemetry and no crash reports.

## Ask AI

The only exception is a browser launch that you start yourself with **Ask AI**. The app does not call any AI API. It opens a URL in your default browser, with the question in the URL, and your browser then talks to the AI service.

- Before first use, the app explains that file information will be sent to the AI service you choose and asks for your consent.
- The question is shown to you in full before anything opens, and you can edit it.
- It can include the file name, extension, size, modified time, path, attributes (such as hidden, system, online-only), the sync service name, the app's classification and matching rule, for folders the total size, file count and top extensions, and the OS name and version.
- The user name in paths is replaced with `%USERPROFILE%`. UNC host names and anything that looks like an email address are also masked.
- A "file name only" option omits the path.
- File contents are never sent.
- The URL templates are editable settings, and are not guaranteed by the AI services.

## Local data

All of the following stays on your computer:

- **Settings:** `%APPDATA%\OpenDiskSaver\settings.json`
- **Logs:** `%LOCALAPPDATA%\OpenDiskSaver\logs\`. Local log files that rotate when they reach a size limit. File paths are kept out of logs where possible.
- **Action journal:** `%LOCALAPPDATA%\OpenDiskSaver\journal\`. One JSON Lines file per launch, recording each action, including file paths, so actions can be reviewed and undone. Journal files are kept for 90 days by default and can be exported as CSV from the History screen.

Removing these folders removes the data.
