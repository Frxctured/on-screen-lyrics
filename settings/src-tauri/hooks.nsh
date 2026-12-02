; Kills the overlay so an upgrade or uninstall can replace its exe. Settings and cache in %LOCALAPPDATA%\OnScreenLyrics stay.
!macro NSIS_HOOK_PREINSTALL
  nsExec::Exec 'taskkill /IM OnScreenLyrics.exe /F'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  nsExec::Exec 'taskkill /IM OnScreenLyrics.exe /F'
  ; Same key and name as AUTOSTART_KEY / AUTOSTART_NAME in src/lib.rs.
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "OnScreenLyrics"
!macroend
