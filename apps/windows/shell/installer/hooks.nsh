; Inputs are supplied by the release pipeline after publisher/hash verification.
; Capture the hook directory at parse time (the generated installer lives elsewhere).
!define NF_RELEASE_INPUTS "${__FILEDIR__}\..\release-inputs"
!define NF_MIN_ENGINE "132.0.0.0"
!include "${__FILEDIR__}\notification.nsh"

!macro NF_CheckEngine
  StrCpy $R0 ""
  ReadRegStr $R1 HKLM32 "SOFTWARE\Microsoft\EdgeUpdate\Clients\${WEBVIEW2APPGUID}" "pv"
  ${If} $R1 != ""
    ${VersionCompare} "$R1" "${NF_MIN_ENGINE}" $R2
    ${If} $R2 != 2
      StrCpy $R0 "present"
    ${EndIf}
  ${EndIf}
  ReadRegStr $R1 HKCU "SOFTWARE\Microsoft\EdgeUpdate\Clients\${WEBVIEW2APPGUID}" "pv"
  ${If} $R1 != ""
    ${VersionCompare} "$R1" "${NF_MIN_ENGINE}" $R2
    ${If} $R2 != 2
      StrCpy $R0 "present"
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  Push $R0
  Push $R1
  Push $R2
  !insertmacro NF_CheckEngine
  StrCmp $R0 "present" nf_engine_ready
  IfSilent nf_engine_unavailable 0
  MessageBox MB_YESNO|MB_DEFBUTTON2|MB_ICONQUESTION "Microsoft Edge WebView2 Runtime is required. Allow the Microsoft bootstrapper to download it now? Choose No to use the full offline kit." IDYES nf_engine_consent
  Goto nf_engine_unavailable
  nf_engine_consent:
    InitPluginsDir
    SetOutPath "$PLUGINSDIR"
    File "/oname=MicrosoftEdgeWebview2Setup.exe" "${NF_RELEASE_INPUTS}\MicrosoftEdgeWebview2Setup.exe"
    ClearErrors
    ExecWait '"$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe" /install' $R1
    IfErrors nf_engine_unavailable
    IntCmp $R1 0 0 nf_engine_unavailable nf_engine_unavailable
    !insertmacro NF_CheckEngine
    StrCmp $R0 "present" nf_engine_ready
  nf_engine_unavailable:
    DetailPrint "WebView2 unavailable. Install the signed runtime from the matching full offline kit, then rerun setup."
    IfSilent +2 0
    MessageBox MB_OK|MB_ICONEXCLAMATION "Setup stopped. Use the full offline kit for your CPU architecture, install its Microsoft-signed runtime, then rerun setup."
    SetErrorLevel 1
    Abort
  nf_engine_ready:
    SetOutPath "$INSTDIR"
    Pop $R2
    Pop $R1
    Pop $R0
!macroend

!macro NSIS_HOOK_POSTINSTALL
  SetOutPath "$INSTDIR"
  File "/oname=THIRD-PARTY-NOTICES.txt" "${NF_RELEASE_INPUTS}\THIRD-PARTY-NOTICES.txt"
  !insertmacro NF_NotificationInstall
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro NF_NotificationUninstall
  Delete "$INSTDIR\THIRD-PARTY-NOTICES.txt"
!macroend
