; Keel NSIS Installer & Uninstaller Hooks
; Cleans up Keel's CLI shims (%LOCALAPPDATA%\Keel\bin) and User PATH entry on full uninstall
; while preserving user state during in-place updates ($UpdateMode = 1).

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    Delete "$LOCALAPPDATA\Keel\bin\docker.cmd"
    Delete "$LOCALAPPDATA\Keel\bin\docker-compose.cmd"
    Delete "$LOCALAPPDATA\Keel\bin\keel-docker-pipe.cmd"
    RMDir "$LOCALAPPDATA\Keel\bin"

    ; Remove %LOCALAPPDATA%\Keel\bin from HKCU User PATH safely (case-insensitive)
    nsExec::ExecToStack 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "$$target = [IO.Path]::GetFullPath((Join-Path $$env:LOCALAPPDATA ''Keel\bin'')).TrimEnd(''\'',''/'').ToLowerInvariant(); $$cur = [Environment]::GetEnvironmentVariable(''Path'', ''User''); if ($$cur) { $$kept = ($$cur -split '';'' | Where-Object { $$_.Trim() -ne '''' -and $$_.Trim().Trim(''"'').TrimEnd(''\'',''/'').ToLowerInvariant() -ne $$target }); [Environment]::SetEnvironmentVariable(''Path'', ($$kept -join '';''), ''User'') }"'
    Pop $0
    Pop $1

    ${If} $DeleteAppDataCheckboxState = 1
      nsExec::ExecToStack 'wsl.exe --unregister keel-wsl'
      Pop $0
      Pop $1
      RmDir /r "$LOCALAPPDATA\Keel"
    ${EndIf}
  ${EndIf}
!macroend
