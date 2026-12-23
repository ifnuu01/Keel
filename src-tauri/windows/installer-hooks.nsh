; Keel NSIS Installer & Uninstaller Hooks
; Cleans up Keel's CLI shims (%LOCALAPPDATA%\Keel\bin) and User PATH entry on full uninstall
; while preserving user state during in-place updates ($UpdateMode = 1).

!macro NSIS_HOOK_POSTINSTALL
  ; Releases up to v0.1.4 shipped the CLI under a name the shims never found
  Delete "$INSTDIR\keel_cli.exe"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
    ; Removes the shims and Keel's User PATH entry without touching any other entry
    nsExec::ExecToStack '"$INSTDIR\keel-cli.exe" shim-uninstall'
    Pop $0
    Pop $1
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    Delete "$LOCALAPPDATA\Keel\bin\docker.cmd"
    Delete "$LOCALAPPDATA\Keel\bin\docker-compose.cmd"
    Delete "$LOCALAPPDATA\Keel\bin\keel-docker-pipe.cmd"
    Delete "$LOCALAPPDATA\Keel\bin\keel-cli.exe"
    RMDir "$LOCALAPPDATA\Keel\bin"

    ${If} $DeleteAppDataCheckboxState = 1
      nsExec::ExecToStack 'wsl.exe --unregister keel-wsl'
      Pop $0
      Pop $1
      RmDir /r "$LOCALAPPDATA\Keel"
    ${EndIf}
  ${EndIf}
!macroend
