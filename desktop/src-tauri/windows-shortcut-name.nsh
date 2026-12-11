; Open Dash shortcut display names for the NSIS installer.
;
; productName stays "Pi Dash" (frozen D1: NSIS install folder, uninstall key,
; ARP entry), the desktop binary name stays (D3), the deep-link scheme
; stays (D4). Only the shortcut (*.lnk) display names become "Open Dash".
;
; Wired in via bundle.windows.nsis.installerHooks in tauri.conf.json.
; The template includes this file at the top of installer.nsi and calls each
; NSIS_HOOK_* macro only if defined, so defining two of the four is enough.
;
; Coverage notes (read before touching this file):
; - Start-menu shortcut: created/updated in the install section, renamed here
;   in POSTINSTALL. Both the $SMPROGRAMS root and the start-menu-folder
;   variant are handled, mirroring the uninstaller's dual-path removal.
; - Desktop shortcut: created in the install section for silent/passive
;   installs (renamed here) and carried over untouched on updates (renamed
;   here too, since this runs on whatever exists, not just what was created).
;   LIMITATION: the finish-page "Create Desktop Shortcut" checkbox runs after
;   the install section, so on a fresh interactive install with that box
;   checked the desktop link keeps the old name until 456 follow-up. Target,
;   count and upgrade behavior are unaffected: still exactly one link.
; - Updates ($UpdateMode = 1): PREUNINSTALL skips removal (the new installer
;   recreates and POSTINSTALL renames), matching the template's own guard, so
;   an in-place update leaves exactly one shortcut.
; - Rename overwrites: the old display name is Delete()d first because NSIS
;   Rename fails when the destination exists (update with a carried-over link
;   would otherwise leave two). Delete on a missing file is a no-op.

!macro NSIS_HOOK_POSTINSTALL
  ; Display name is "Open Dash"; productName stays "Pi Dash" (frozen D1).
  Delete "$SMPROGRAMS\$AppStartMenuFolder\Open Dash.lnk"
  IfFileExists "$SMPROGRAMS\$AppStartMenuFolder\Pi Dash.lnk" 0 +2
    Rename "$SMPROGRAMS\$AppStartMenuFolder\Pi Dash.lnk" "$SMPROGRAMS\$AppStartMenuFolder\Open Dash.lnk"
  Delete "$SMPROGRAMS\Open Dash.lnk"
  IfFileExists "$SMPROGRAMS\Pi Dash.lnk" 0 +2
    Rename "$SMPROGRAMS\Pi Dash.lnk" "$SMPROGRAMS\Open Dash.lnk"
  Delete "$DESKTOP\Open Dash.lnk"
  IfFileExists "$DESKTOP\Pi Dash.lnk" 0 +2
    Rename "$DESKTOP\Pi Dash.lnk" "$DESKTOP\Open Dash.lnk"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; Remove the renamed shortcuts on true uninstalls only.
  !insertmacro MUI_STARTMENU_GETFOLDER Application $AppStartMenuFolder
  ${If} $UpdateMode <> 1
    Delete "$SMPROGRAMS\Open Dash.lnk"
    ${If} $AppStartMenuFolder != ""
      Delete "$SMPROGRAMS\$AppStartMenuFolder\Open Dash.lnk"
    ${EndIf}
    Delete "$DESKTOP\Open Dash.lnk"
  ${EndIf}
!macroend
