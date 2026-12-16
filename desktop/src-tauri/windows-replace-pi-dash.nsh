; Replace a previous "Pi Dash" install with this "Open Dash" one (NSIS).
;
; Wired in via bundle.windows.nsis.installerHooks in tauri.conf.json. The
; template includes this file at the top of installer.nsi and calls each
; NSIS_HOOK_* macro only if it is defined.
;
; Why: the NSIS install folder, uninstall key and Start-menu/desktop shortcut
; names all come from productName. Until 2026-12 it was "Pi Dash"; it is now
; "Open Dash" (D1). Without this hook, installing or auto-updating to an
; Open Dash build would leave the old Pi Dash install next to it: two apps,
; two uninstall entries, two sets of shortcuts.
;
; What it does, before the new files are installed (PREINSTALL runs ahead of
; the template's shortcut and deep-link registration, so those are written
; fresh for Open Dash afterwards):
; - finds the old product's uninstall key in HKCU and HKLM;
; - runs its own uninstaller silently and waits for it (`_?=` keeps it from
;   copying itself to %TEMP% and returning early). No /DELETEAPPDATA, so
;   app data under %APPDATA%/%LOCALAPPDATA%\<identifier> is kept: the
;   identifier did not change (D2), so the new app finds the same data and
;   sign-in;
; - removes the leftover uninstall.exe and the old folder if it is empty.
;
; The old uninstaller also removes the old shortcuts (including the
; "Open Dash.lnk" names its own hook gave them) and the old pidash:// handler;
; the template then recreates both for the new install. The executable name
; (pi-dash-desktop.exe, D3) did not change, so the template's own running-app
; check covers the old app too.
;
; The test build (productName "Open Dash Test") replaces "Pi Dash Test" only,
; never the production app, and vice versa.

; This file is included before the template defines PRODUCTNAME, so the old
; name is chosen inside NSIS_HOOK_PREINSTALL (macros expand at the call site,
; after the define), never at the top level.

Var OpenDashOldDir

!macro OPEN_DASH_REMOVE_OLD_INSTALL ROOT OLDKEY OLDNAME
  ClearErrors
  ReadRegStr $OpenDashOldDir ${ROOT} "${OLDKEY}" "InstallLocation"
  ${IfNot} ${Errors}
  ${AndIf} $OpenDashOldDir != ""
    ; InstallLocation is written quoted ("C:\...\Pi Dash"); strip the quotes.
    StrCpy $0 $OpenDashOldDir 1
    ${If} $0 == '"'
      StrCpy $OpenDashOldDir $OpenDashOldDir "" 1
      StrCpy $OpenDashOldDir $OpenDashOldDir -1
    ${EndIf}
    ${If} ${FileExists} "$OpenDashOldDir\uninstall.exe"
      DetailPrint "Removing the previous ${OLDNAME} install from $OpenDashOldDir"
      ExecWait '"$OpenDashOldDir\uninstall.exe" /S _?=$OpenDashOldDir'
      Delete "$OpenDashOldDir\uninstall.exe"
      RMDir "$OpenDashOldDir"
    ${EndIf}
    ; If the uninstaller was missing or failed, drop the stale entry so
    ; "Apps & features" does not keep listing an app that is gone.
    ${IfNot} ${FileExists} "$OpenDashOldDir\*.*"
      DeleteRegKey ${ROOT} "${OLDKEY}"
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !if "${PRODUCTNAME}" == "Open Dash Test"
    !define /redef OPEN_DASH_OLD_PRODUCTNAME "Pi Dash Test"
  !else if "${PRODUCTNAME}" == "Open Dash"
    !define /redef OPEN_DASH_OLD_PRODUCTNAME "Pi Dash"
  !else
    !error "windows-replace-pi-dash.nsh: unexpected productName '${PRODUCTNAME}'"
  !endif
  !insertmacro OPEN_DASH_REMOVE_OLD_INSTALL HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${OPEN_DASH_OLD_PRODUCTNAME}" "${OPEN_DASH_OLD_PRODUCTNAME}"
  !insertmacro OPEN_DASH_REMOVE_OLD_INSTALL HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${OPEN_DASH_OLD_PRODUCTNAME}" "${OPEN_DASH_OLD_PRODUCTNAME}"
!macroend
