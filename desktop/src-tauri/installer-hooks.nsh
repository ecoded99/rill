!macro NSIS_HOOK_PREINSTALL
  ${GetOptions} $CMDLINE "/RILLBACKGROUND" $0
  IfErrors stop_services
  ClearErrors
  FileOpen $3 "$INSTDIR\rill-desktop.exe" a
  IfErrors background_busy
  FileClose $3
  Goto stop_services
  background_busy:
  SetErrorLevel 1
  Abort
  stop_services:
  IfFileExists "$INSTDIR\rill-host.exe" 0 done_stop
  nsExec::ExecToStack '"$INSTDIR\rill-host.exe" --stop-services'
  Pop $0
  Pop $1
  StrCmp $0 "0" wait_for_host
  IfSilent +2
  MessageBox MB_OK|MB_ICONSTOP "Windows could not stop Rill before the upgrade. $1"
  Abort
  wait_for_host:
  ; The SCM can report Stopped before Windows releases the executable image.
  StrCpy $2 30
  check_host_file:
  ClearErrors
  FileOpen $3 "$INSTDIR\rill-host.exe" a
  IfErrors host_busy
  FileClose $3
  Goto done_stop
  host_busy:
  Sleep 100
  IntOp $2 $2 - 1
  IntCmp $2 0 0 0 check_host_file
  nsExec::Exec '"$INSTDIR\rill-host.exe" --install-services'
  Pop $0
  SetErrorLevel 1
  IfSilent +2
  MessageBox MB_OK|MB_ICONSTOP "Windows is still using the Rill host executable. The Rill host was not updated."
  Abort
  done_stop:
!macroend

!macro NSIS_HOOK_POSTINSTALL
  nsExec::ExecToStack '"$INSTDIR\rill-host.exe" --version'
  Pop $0
  Pop $1
  StrCmp $0 "0" 0 unexpected_host
  StrCmp $1 "rill-host ${VERSION}$\n" correct_host
  StrCmp $1 "rill-host ${VERSION}$\r$\n" correct_host
  StrCmp $1 "rill-host ${VERSION}" correct_host
  unexpected_host:
  nsExec::Exec '"$INSTDIR\rill-host.exe" --install-services'
  Pop $0
  SetErrorLevel 1
  IfSilent +2
  MessageBox MB_OK|MB_ICONSTOP "The installer did not install Rill host ${VERSION}."
  Abort
  correct_host:
  nsExec::ExecToStack '"$INSTDIR\rill-host.exe" --install-services'
  Pop $0
  Pop $1
  StrCmp $0 "0" done_install
  SetErrorLevel 1
  IfSilent +2
  MessageBox MB_OK|MB_ICONEXCLAMATION "Windows could not start Rill's system services. Open Rill to share the signed-in desktop. $1"
  done_install:
  ; Tauri's /R check also matches /RILLBACKGROUND. Leave the desktop app
  ; closed after a successful service update so future updates can run idle.
  IfSilent 0 done_background
  ${GetOptions} $CMDLINE "/RILLBACKGROUND" $2
  IfErrors done_background
  StrCmp $0 "0" 0 +2
  SetErrorLevel 0
  Quit
  done_background:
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
  Delete "$INSTDIR\.rill-update.exe"
!macroend
