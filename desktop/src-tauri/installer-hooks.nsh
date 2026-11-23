!macro NSIS_HOOK_PREINSTALL
  IfFileExists "$INSTDIR\rill-host.exe" 0 done_stop
  nsExec::ExecToStack '"$INSTDIR\rill-host.exe" --stop-services'
  Pop $0
  Pop $1
  StrCmp $0 "0" done_stop
  MessageBox MB_OK|MB_ICONSTOP "Windows could not stop Rill before the upgrade. $1"
  Abort
  done_stop:
!macroend

!macro NSIS_HOOK_POSTINSTALL
  nsExec::ExecToStack '"$INSTDIR\rill-host.exe" --install-services'
  Pop $0
  Pop $1
  StrCmp $0 "0" done_install
  MessageBox MB_OK|MB_ICONEXCLAMATION "Windows could not start Rill's system services. Open Rill to share the signed-in desktop. $1"
  done_install:
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  IfFileExists "$INSTDIR\rill-host.exe" 0 done_remove
  nsExec::ExecToStack '"$INSTDIR\rill-host.exe" --remove-services'
  Pop $0
  Pop $1
  StrCmp $0 "0" done_remove
  MessageBox MB_OK|MB_ICONSTOP "Windows could not remove the Rill services. $1"
  Abort
  done_remove:
!macroend
