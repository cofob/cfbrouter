; Run from the MSI Binary table before InstallValidate, including quiet upgrades.
Unicode true
RequestExecutionLevel user
Name "cfbrouter"
OutFile "close.exe"
SilentInstall silent
!include "FileFunc.nsh"

Function CheckExecutable
  ; An old build without the quit event may still be mapped. Never kill a
  ; process by name or replace its files while it is serving requests.
  IfFileExists "$LOCALAPPDATA\cfbrouter\$1" 0 done
  System::Call 'kernel32::CreateFileW(w "$LOCALAPPDATA\cfbrouter\$1", i 0x40000000, i 7, p 0, i 3, i 0, p 0) p.r2'
  StrCmp $2 -1 locked
  System::Call 'kernel32::CloseHandle(p r2)'
  Goto done
locked:
  StrCpy $3 1
done:
FunctionEnd

Section
  ${GetParameters} $4
retry:
  System::Call 'kernel32::OpenEventW(i 2, i 0, w "Local\cfbrouter.desktop.quit") p.r0'
  StrCmp $0 0 legacy
  System::Call 'kernel32::SetEvent(p r0)'
  System::Call 'kernel32::CloseHandle(p r0)'
  StrCpy $5 900
  Goto wait
legacy:
  StrCpy $5 15
wait:
  StrCpy $3 0
  StrCpy $1 "cfbrouter-desktop.exe"
  Call CheckExecutable
  StrCpy $1 "cfbrouter-agent.exe"
  Call CheckExecutable
  StrCmp $3 0 success
  Sleep 100
  IntOp $5 $5 - 1
  IntCmp $5 0 blocked blocked wait
blocked:
  StrCmp $4 5 0 failure
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Choose Quit cfbrouter in the tray and stop any running cfbrouter agent, then retry." IDRETRY retry
failure:
  SetErrorLevel 1
  Quit
success:
  SetErrorLevel 0
SectionEnd
