!macro NSIS_HOOK_POSTINSTALL
  ; Install the official Microsoft-signed WinFsp v2.2 driver automatically when absent so
  ; Windows users get live multiplayer mod sync out of the box (skips with zero UAC when present).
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
    ExecWait '"$SYSDIR\msiexec.exe" /i "$INSTDIR\runtime\winfsp-2.2.26323.msi" /qb /norestart' $1
    IntCmp $1 0 _glamour_winfsp_done
    IntCmp $1 3010 _glamour_winfsp_done
      DetailPrint "WinFsp setup exited with code $1 (you can retry anytime from Glamour Health)."
_glamour_winfsp_done:
!macroend
