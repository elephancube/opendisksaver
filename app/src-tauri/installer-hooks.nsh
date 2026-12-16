; Installs the elevated MFT helper next to opendisksaver.exe (ods_win::mft_pipe::default_helper_path).
; `beforeBuildCommand` (pnpm build:helper --release) builds it into the workspace's target\release.
; The hook is inlined into target\release\nsis\x64\installer.nsi, so ${__FILEDIR__}\..\.. is target\release.
; The installer is per-machine (Program Files), so a standard user cannot replace the helper.

!macro NSIS_HOOK_POSTINSTALL
  SetOutPath "$INSTDIR"
  File "/oname=ods-mft-helper.exe" "${__FILEDIR__}\..\..\ods-mft-helper.exe"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  Delete "$INSTDIR\ods-mft-helper.exe"
!macroend
