; Replace a previous "Pi Dash" install with this "Open Dash" one (NSIS).
;
; Wired in via bundle.windows.nsis.installerHooks in tauri.conf.json. The
; template includes this file at the top of installer.nsi (before it defines
; PRODUCTNAME) and calls each NSIS_HOOK_* macro only if it is defined.
;
; Why: the NSIS install folder, uninstall key and shortcut names all come from
; productName. Until 2026-12 it was "Pi Dash"; it is now "Open Dash" (D1).
; Tauri's own "replace the previous install" logic keys on the current
; productName, so without this hook an install or in-app update would leave
; the old Pi Dash next to Open Dash: two apps, two uninstall entries.
;
; PREINSTALL (before files, shortcuts and the pidash:// handler are written):
; 1. Old NSIS install (always per-user, HKCU: installMode was never set):
;    run its own uninstaller silently and wait (`_?=` stops it from copying
;    itself to %TEMP% and returning early). No /DELETEAPPDATA, so app data in
;    %APPDATA%/%LOCALAPPDATA%\<identifier> is kept: the identifier did not
;    change (D2), so Open Dash finds the same data and sign-in. Only on exit
;    code 0 is the leftover uninstall.exe and empty folder removed; on failure
;    the old install is left intact and uninstallable.
; 2. Old MSI install (per-machine, HKLM): MSI users update through this NSIS
;    installer, and the template's own WiX migration (FindWixInstall) looks for
;    the new name only. Find the entry whose DisplayName is the old name and
;    Publisher is ours, with an msiexec UninstallString, and run that
;    uninstall (Windows asks for admin consent, as for the template's own
;    WiX migration).
; Before uninstalling, it records which shortcuts the old app had (the MSI
; always had a Start-menu link).
;
; POSTINSTALL: the old uninstaller removed those shortcuts, and in update mode
; (in-app updates run this installer with /UPDATE) the template does not
; create new ones, so recreate the Start-menu and desktop shortcuts the user
; had, under the new name.
;
; The executable name (pi-dash-desktop.exe, D3) did not change, so the
; template's running-app check covers the old app too.
;
; The test build ("Open Dash Test") replaces only "Pi Dash Test", never the
; production app; any other productName fails the build. The old name is
; chosen inside the macros (expanded after PRODUCTNAME is defined).

Var OpenDashOldDir
Var OpenDashOldCmd
Var OpenDashExit
Var OpenDashScratch
Var OpenDashIndex
Var OpenDashKey
Var OpenDashMigrated
Var OpenDashHadStartMenu
Var OpenDashHadDesktop

!macro OPEN_DASH_OLD_NAME
  !if "${PRODUCTNAME}" == "Open Dash Test"
    !define /redef OPEN_DASH_OLD_PRODUCTNAME "Pi Dash Test"
  !else if "${PRODUCTNAME}" == "Open Dash"
    !define /redef OPEN_DASH_OLD_PRODUCTNAME "Pi Dash"
  !else
    !error "windows-replace-pi-dash.nsh: unexpected productName '${PRODUCTNAME}'"
  !endif
!macroend

; Remember the old app's shortcuts (old name, or "Open Dash" for the ones the
; previous release's hook renamed) before its uninstaller deletes them.
!macro OPEN_DASH_NOTE_OLD_SHORTCUTS
  ${If} ${FileExists} "$SMPROGRAMS\${OPEN_DASH_OLD_PRODUCTNAME}.lnk"
  ${OrIf} ${FileExists} "$SMPROGRAMS\${PRODUCTNAME}.lnk"
  ${OrIf} ${FileExists} "$SMPROGRAMS\${OPEN_DASH_OLD_PRODUCTNAME}\${OPEN_DASH_OLD_PRODUCTNAME}.lnk"
  ${OrIf} ${FileExists} "$SMPROGRAMS\${OPEN_DASH_OLD_PRODUCTNAME}\${PRODUCTNAME}.lnk"
    StrCpy $OpenDashHadStartMenu 1
  ${EndIf}
  ${If} ${FileExists} "$DESKTOP\${OPEN_DASH_OLD_PRODUCTNAME}.lnk"
  ${OrIf} ${FileExists} "$DESKTOP\${PRODUCTNAME}.lnk"
    StrCpy $OpenDashHadDesktop 1
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro OPEN_DASH_OLD_NAME
  StrCpy $OpenDashMigrated 0
  StrCpy $OpenDashHadStartMenu 0
  StrCpy $OpenDashHadDesktop 0

  ; 1. Old per-user NSIS install.
  ClearErrors
  ReadRegStr $OpenDashOldDir HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${OPEN_DASH_OLD_PRODUCTNAME}" "InstallLocation"
  ${IfNot} ${Errors}
  ${AndIf} $OpenDashOldDir != ""
    ; InstallLocation is written quoted ("C:\...\Pi Dash"); strip the quotes.
    StrCpy $OpenDashScratch $OpenDashOldDir 1
    ${If} $OpenDashScratch == '"'
      StrCpy $OpenDashOldDir $OpenDashOldDir "" 1
      StrCpy $OpenDashOldDir $OpenDashOldDir -1
    ${EndIf}
    ${If} ${FileExists} "$OpenDashOldDir\uninstall.exe"
      !insertmacro OPEN_DASH_NOTE_OLD_SHORTCUTS
      DetailPrint "Removing the previous ${OPEN_DASH_OLD_PRODUCTNAME} install from $OpenDashOldDir"
      ClearErrors
      ExecWait '"$OpenDashOldDir\uninstall.exe" /S _?=$OpenDashOldDir' $OpenDashExit
      ${If} ${Errors}
      ${OrIf} $OpenDashExit != 0
        DetailPrint "The ${OPEN_DASH_OLD_PRODUCTNAME} uninstaller did not finish (exit $OpenDashExit); leaving it installed."
      ${Else}
        StrCpy $OpenDashMigrated 1
        Delete "$OpenDashOldDir\uninstall.exe"
        RMDir "$OpenDashOldDir"
      ${EndIf}
    ${EndIf}
  ${EndIf}

  ; 2. Old per-machine MSI install.
  StrCpy $OpenDashIndex 0
  ${Do}
    EnumRegKey $OpenDashKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall" $OpenDashIndex
    ${If} $OpenDashKey == ""
      ${Break}
    ${EndIf}
    IntOp $OpenDashIndex $OpenDashIndex + 1
    ReadRegStr $OpenDashScratch HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\$OpenDashKey" "DisplayName"
    ${If} $OpenDashScratch == "${OPEN_DASH_OLD_PRODUCTNAME}"
      ReadRegStr $OpenDashScratch HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\$OpenDashKey" "Publisher"
      ${If} $OpenDashScratch == "${MANUFACTURER}"
        ReadRegStr $OpenDashOldCmd HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\$OpenDashKey" "UninstallString"
        ${StrCase} $OpenDashScratch $OpenDashOldCmd "L"
        ${StrLoc} $OpenDashScratch $OpenDashScratch "msiexec" ">"
        ${If} $OpenDashScratch != ""
          ; The MSI installed per machine: its links are in the all-users
          ; Start menu ("Pi Dash" folder, always) and Public desktop.
          StrCpy $OpenDashHadStartMenu 1
          SetShellVarContext all
          ${If} ${FileExists} "$DESKTOP\${OPEN_DASH_OLD_PRODUCTNAME}.lnk"
          ${OrIf} ${FileExists} "$DESKTOP\${PRODUCTNAME}.lnk"
            StrCpy $OpenDashHadDesktop 1
          ${EndIf}
          SetShellVarContext current
          DetailPrint "Removing the previous ${OPEN_DASH_OLD_PRODUCTNAME} MSI install"
          ClearErrors
          ExecWait '$OpenDashOldCmd' $OpenDashExit
          ${IfNot} ${Errors}
          ${AndIf} $OpenDashExit == 0
            StrCpy $OpenDashMigrated 1
          ${Else}
            DetailPrint "The ${OPEN_DASH_OLD_PRODUCTNAME} MSI uninstall did not finish (exit $OpenDashExit); leaving it installed."
          ${EndIf}
          ${Break}
        ${EndIf}
      ${EndIf}
    ${EndIf}
  ${Loop}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Recreate the shortcuts the replaced app had, under the new name. A fresh
  ; non-update install already created them (CreateShortcut overwrites).
  ${If} $OpenDashMigrated = 1
    ${If} $OpenDashHadStartMenu = 1
    ${AndIfNot} ${FileExists} "$SMPROGRAMS\${PRODUCTNAME}.lnk"
      CreateShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
      !ifmacrodef SetLnkAppUserModelId
        !insertmacro SetLnkAppUserModelId "$SMPROGRAMS\${PRODUCTNAME}.lnk"
      !endif
    ${EndIf}
    ${If} $OpenDashHadDesktop = 1
    ${AndIfNot} ${FileExists} "$DESKTOP\${PRODUCTNAME}.lnk"
      CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
      !ifmacrodef SetLnkAppUserModelId
        !insertmacro SetLnkAppUserModelId "$DESKTOP\${PRODUCTNAME}.lnk"
      !endif
    ${EndIf}
  ${EndIf}
!macroend
