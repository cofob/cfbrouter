Unicode true
RequestExecutionLevel user
Name "cfbrouter"
Icon "cfbrouter.ico"
OutFile "cfbrouter-installer.exe"
SetCompressor zlib
SetCompress off
SilentInstall silent
!include "FileFunc.nsh"

; Delegate installation and removal to Windows Installer. Both entry points
; install the same MSI and create a single Programs and Features entry.
Section
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File "cfbrouter.msi"
  ${GetParameters} $0
  StrCpy $1 "/i"
  StrCpy $2 ""
  ${GetOptions} $0 "/uninstall" $3
  IfErrors +2
    StrCpy $1 "/x"
  ${GetOptions} $0 "/quiet" $3
  IfErrors +2
    StrCpy $2 "/qn"
  ExecWait '"$SYSDIR\msiexec.exe" $1 "$PLUGINSDIR\cfbrouter.msi" $2 /norestart' $4
  IfErrors 0 +2
    StrCpy $4 1
  SetErrorLevel $4
SectionEnd
