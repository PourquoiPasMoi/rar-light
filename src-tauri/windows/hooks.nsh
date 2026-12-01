; Remove the per-user Explorer menu entries when RAR Light is uninstalled.
!macro NSIS_HOOK_PREUNINSTALL
  DeleteRegKey HKCU "Software\Classes\*\shell\RarLight.Archive"
  DeleteRegKey HKCU "Software\Classes\*\shell\RarLight.Pack"
  DeleteRegKey HKCU "Software\Classes\Directory\shell\RarLight.Pack"
!macroend
