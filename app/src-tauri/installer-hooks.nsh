; Installs the elevated MFT helper next to opendisksaver.exe (ods_win::mft_pipe::default_helper_path).
; `beforeBuildCommand` (pnpm build:helper --release) builds it into the workspace's target\release.
; The hook is inlined into target\release\nsis\x64\installer.nsi, so ${__FILEDIR__}\..\.. is target\release.
; The installer is per-machine (Program Files), so a standard user cannot replace the helper.
;
; Upgrade over a running install: Tauri's script already asks to close opendisksaver.exe. The
; helper only runs during a fast scan and exits with it; if it is still running, the old copy
; is moved aside and removed on reboot so the new one can be written.

!macro NSIS_HOOK_PREINSTALL
  ; Delete reports an error only for a file that exists and is in use.
  ClearErrors
  Delete "$INSTDIR\ods-mft-helper.exe"
  IfErrors 0 +2
    Rename "$INSTDIR\ods-mft-helper.exe" "$INSTDIR\ods-mft-helper.exe.old"
!macroend

!macro NSIS_HOOK_POSTINSTALL
  SetOutPath "$INSTDIR"
  File "/oname=ods-mft-helper.exe" "${__FILEDIR__}\..\..\ods-mft-helper.exe"
  Delete /REBOOTOK "$INSTDIR\ods-mft-helper.exe.old"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  Delete /REBOOTOK "$INSTDIR\ods-mft-helper.exe"
  Delete /REBOOTOK "$INSTDIR\ods-mft-helper.exe.old"
!macroend

; The "delete the application data" checkbox of Tauri's uninstaller only covers the folders named
; after the bundle identifier (WebView2 data). The app keeps its settings, journal and logs in
; OpenDiskSaver folders, so remove those too, under the same conditions (ticked, not an update).
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    SetShellVarContext current
    RmDir /r "$APPDATA\OpenDiskSaver"
    RmDir /r "$LOCALAPPDATA\OpenDiskSaver"
  ${EndIf}
!macroend
