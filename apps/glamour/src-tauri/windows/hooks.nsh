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
  Pop $1
  Pop $0
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; Best-effort headless cleanup of Steam Launch Options, Deadlock gameinfo.gi, and virtual mountpoint
  ; before the NSIS uninstaller removes Glamour's binaries (preserves user's local mod library).
  Push $0
  IfFileExists "$INSTDIR\Glamour.exe" 0 _glamour_preun_lower
    DetailPrint "Cleaning Deadlock launch options and gameinfo.gi..."
    ExecWait '"$INSTDIR\Glamour.exe" --uninstall-cleanup' $0
    Goto _glamour_preun_done
_glamour_preun_lower:
  IfFileExists "$INSTDIR\glamour.exe" 0 _glamour_preun_done
    DetailPrint "Cleaning Deadlock launch options and gameinfo.gi..."
    ExecWait '"$INSTDIR\glamour.exe" --uninstall-cleanup' $0
_glamour_preun_done:
  Pop $0
!macroend
