# Privacy

## Network and telemetry

In v1.0, OpenDiskSaver itself makes no network connections. It sends no telemetry and no crash reports. The installer may download the Microsoft Edge WebView2 Runtime if your PC does not have it; that download is done by the installer, not by the app.

## Ask AI

The only exception is a browser launch that you start yourself with **Ask AI**. The app does not call any AI API. It opens a URL in your default browser, with the question in the URL, and your browser then talks to the AI service. The app also copies the question to the clipboard (needed when it is too long for a link).

- Before first use, the app explains that file information will be sent to the AI service you choose and asks for your consent.
- The question is shown to you in full before anything opens, and you can edit it.
- It contains: the item's name; its location (the folder path), unless you choose **Send only the file name (no location)**; its size, if known; this app's assessment (for example "safe to delete") and the matching rule's description, if any; and the text "OS: Windows". No file contents, attributes, dates, sync service names or OS version are included.
- Before the text is shown, personal information is masked: the user name in profile paths is replaced (`C:\Users\<name>` becomes `%USERPROFILE%`, and the same name elsewhere in the text becomes `<user>`), UNC host names become `<host>`, and anything that looks like an e-mail address becomes `<email>`. Masking is pattern-based, so check the text yourself before sending: a file name or folder name can still contain personal information.
- The question is limited to 2000 characters. If it is longer than a link can carry, only the clipboard is used and the AI service opens empty.
- The URL templates are editable settings (defaults: ChatGPT, Claude, Google AI Mode), and are not guaranteed by the AI services. What the AI service does with the question is governed by that service, not by this app.

## Local data

All of the following stays on your computer:

- **Settings:** `%APPDATA%\OpenDiskSaver\settings.json`
- **Logs:** `%LOCALAPPDATA%\OpenDiskSaver\logs\`. Local log files that rotate daily; the newest 7 are kept. File paths and file names are not written at the default log level.
- **Action journal:** `%LOCALAPPDATA%\OpenDiskSaver\journal\`. One JSON Lines file per launch, recording each action, including file paths, so actions can be reviewed and undone. Journal files are kept for 90 days by default (a setting) and can be exported as CSV from the History screen; the CSV is saved in your Downloads folder.
- **Display data:** `%LOCALAPPDATA%\jp.co.elephancube.opendisksaver\`. Cache and profile files that the WebView2 Runtime creates to show the app window.

Removing these folders removes the data.
