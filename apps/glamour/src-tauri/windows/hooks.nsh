!macro NSIS_HOOK_POSTINSTALL
  ; Install the official Microsoft-signed WinFsp v2.2 driver automatically when absent so
  ; Windows users get live multiplayer mod sync out of the box (skips with zero UAC when present).
  Push $0
  Push $1
  IfFileExists "$PROGRAMFILES32\WinFsp\bin\winfsp-x64.dll" _glamour_winfsp_done 0
  IfFileExists "$PROGRAMFILES64\WinFsp\bin\winfsp-x64.dll" _glamour_winfsp_done 0
  ReadRegStr $0 HKLM "SOFTWARE\WOW6432Node\WinFsp" "InstallDir"
  StrCmp $0 "" _glamour_check_reg_native 0
  IfFileExists "$0bin\winfsp-x64.dll" _glamour_winfsp_done 0
  IfFileExists "$0\bin\winfsp-x64.dll" _glamour_winfsp_done 0
_glamour_check_reg_native:
  ReadRegStr $0 HKLM "SOFTWARE\WinFsp" "InstallDir"
  StrCmp $0 "" _glamour_run_winfsp 0
  IfFileExists "$0bin\winfsp-x64.dll" _glamour_winfsp_done 0
  IfFileExists "$0\bin\winfsp-x64.dll" _glamour_winfsp_done 0
_glamour_run_winfsp:
  IfFileExists "$INSTDIR\runtime\winfsp-2.2.26323.msi" 0 _glamour_winfsp_done
    DetailPrint "Installing WinFsp live mod-sync driver..."
    IfSilent _glamour_winfsp_silent _glamour_winfsp_ui
_glamour_winfsp_silent:
    ExecWait '"$SYSDIR\msiexec.exe" /i "$INSTDIR\runtime\winfsp-2.2.26323.msi" /qn /norestart' $1
    Goto _glamour_winfsp_check_rc
_glamour_winfsp_ui:
    ExecWait '"$SYSDIR\msiexec.exe" /i "$INSTDIR\runtime\winfsp-2.2.26323.msi" /qb /norestart' $1
_glamour_winfsp_check_rc:
    IntCmp $1 0 _glamour_winfsp_done
    IntCmp $1 3010 _glamour_winfsp_done
      DetailPrint "WinFsp setup exited with code $1 (you can retry anytime from Glamour Health)."
_glamour_winfsp_done:
  ; Refresh an already-installed Glamour runtime prefix (glamour-agent.exe, Panorama UI,
  ; and launcher scripts) immediately on install/upgrade so Steam never launches a stale agent.
  IfFileExists "$INSTDIR\Glamour.exe" 0 _glamour_post_lower
    DetailPrint "Syncing Glamour runtime files..."
    ExecWait '"$INSTDIR\Glamour.exe" --sync-runtime' $1
    Goto _glamour_post_done
_glamour_post_lower:
  IfFileExists "$INSTDIR\glamour.exe" 0 _glamour_post_done
    DetailPrint "Syncing Glamour runtime files..."
    ExecWait '"$INSTDIR\glamour.exe" --sync-runtime' $1
_glamour_post_done:
  Pop $1
  Pop $0
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; Best-effort headless cleanup of Steam Launch Options, Deadlock gameinfo.gi, and virtual mountpoint
  ; on true user-initiated uninstalls (preserves user's local mod library).
  ;
  ; Skip cleanup during upgrades/reinstalls:
  ; - Tauri's updater sets $UpdateMode = 1 and passes /UPDATE.
  ; - Tauri's interactive upgrade (PageLeaveReinstall) invokes `uninstall.exe /S _?=$INSTDIR`
  ;   in-place with $UpdateMode = 0, so $EXEDIR == $INSTDIR. On a genuine user-initiated
  ;   uninstall (Add/Remove Programs or double-clicking uninstall.exe), NSIS copies itself to
  ;   %TEMP%\~nsu.tmp\Au_.exe and re-executes with `_?=$INSTDIR`, so $EXEDIR != $INSTDIR.
  Push $0
  Push $1
  Push $2
  Push $3
  StrCmp $UpdateMode "1" _glamour_preun_done 0
  StrCmp $EXEDIR $INSTDIR _glamour_preun_done 0
  StrCmp "$EXEDIR\" $INSTDIR _glamour_preun_done 0
  StrLen $1 $CMDLINE
  StrCpy $2 0
_glamour_preun_scan:
  IntCmp $2 $1 _glamour_preun_do_cleanup 0 _glamour_preun_do_cleanup
  StrCpy $3 $CMDLINE 7 $2
  StrCmp $3 "/UPDATE" _glamour_preun_done 0
  IntOp $2 $2 + 1
  Goto _glamour_preun_scan
_glamour_preun_do_cleanup:
  IfFileExists "$INSTDIR\Glamour.exe" 0 _glamour_preun_lower
    DetailPrint "Cleaning Deadlock launch options and gameinfo.gi..."
    ExecWait '"$INSTDIR\Glamour.exe" --uninstall-cleanup' $0
    Goto _glamour_preun_done
_glamour_preun_lower:
  IfFileExists "$INSTDIR\glamour.exe" 0 _glamour_preun_done
    DetailPrint "Cleaning Deadlock launch options and gameinfo.gi..."
    ExecWait '"$INSTDIR\glamour.exe" --uninstall-cleanup' $0
_glamour_preun_done:
  Pop $3
  Pop $2
  Pop $1
  Pop $0
!macroend
