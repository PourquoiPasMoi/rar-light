; The Windows 11 menu DLL can be in use by Explorer's COM host during an
; update. A loaded DLL can still be renamed, so move it aside; RAR Light
; deletes the old copy on its next start.
!macro NSIS_HOOK_PREINSTALL
  Delete "$INSTDIR\rar_light_shell.dll.old"
  IfFileExists "$INSTDIR\rar_light_shell.dll" 0 +2
    Rename "$INSTDIR\rar_light_shell.dll" "$INSTDIR\rar_light_shell.dll.old"
!macroend

; Remove RAR Light's Explorer menus when it is uninstalled.
!macro NSIS_HOOK_PREUNINSTALL
  DeleteRegKey HKCU "Software\Classes\*\shell\RarLight.Archive"
  DeleteRegKey HKCU "Software\Classes\*\shell\RarLight.Pack"
  DeleteRegKey HKCU "Software\Classes\Directory\shell\RarLight.Pack"
  ; Windows 11 menu: unregister the package and remove this PC's certificate
  ; (asks for admin rights only if the certificate is there).
  IfFileExists "$INSTDIR\rar-light.exe" 0 +2
    ExecWait '"$INSTDIR\rar-light.exe" --menu-uninstall'
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  Delete /REBOOTOK "$INSTDIR\rar_light_shell.dll"
  Delete /REBOOTOK "$INSTDIR\rar_light_shell.dll.old"
!macroend
