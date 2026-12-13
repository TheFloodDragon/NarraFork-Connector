; Inputs are supplied by the protected release pipeline after publisher/hash verification.
!define NF_RELEASE_INPUTS "${__FILEDIR__}\..\release-inputs"
!define NF_MIN_ENGINE "132.0.0.0"
!define NF_ENGINE_KEY "SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
!include "${__FILEDIR__}\notification.nsh"

; $R1 = registry pv. Only a four-part numeric version may satisfy the minimum.
Function NF_ProbeVersion
  Push $0
  Push $1
  Push $2
  Push $3
  Push $4
  StrCpy $0 0 ; character offset
  StrCpy $1 0 ; separators
  StrCpy $2 0 ; digits in this part
  nf_version_char:
    StrCpy $3 $R1 1 $0
    StrCmp $3 "" nf_version_end
    IntOp $0 $0 + 1
    StrCmp $3 "." nf_version_dot
    IntFmt $4 "%u" $3
    StrCmp $4 $3 0 nf_version_done
    IntOp $2 $2 + 1
    IntCmp $2 5 nf_version_char nf_version_char nf_version_done
  nf_version_dot:
    StrCmp $2 0 nf_version_done
    StrCpy $2 0
    IntOp $1 $1 + 1
    IntCmp $1 3 nf_version_char nf_version_char nf_version_done
  nf_version_end:
    StrCmp $2 0 nf_version_done
    StrCmp $1 3 0 nf_version_done
    ${VersionCompare} "$R1" "${NF_MIN_ENGINE}" $R2
    StrCmp $R2 2 nf_version_done
    StrCpy $R0 "present"
  nf_version_done:
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
FunctionEnd

!macro NF_CheckEngine
  StrCpy $R0 ""
  ReadRegStr $R1 HKLM32 "${NF_ENGINE_KEY}" "pv"
  Call NF_ProbeVersion
  ReadRegStr $R1 HKCU "${NF_ENGINE_KEY}" "pv"
  Call NF_ProbeVersion
!macroend

!macro NSIS_HOOK_PREINSTALL
  ; Tauri defines these after including hooks, so verify them at macro expansion.
  !if "${BUNDLEID}" != "${NF_TOAST_AUMID}"
    !error "Installer and notification application identities must match"
  !endif
  !ifdef NF_CONNECTOR_STANDALONE
    !if "${PRODUCTNAME}" != "NarraFork Connector Standalone"
      !error "Standalone must use an independent product/install directory"
    !endif
    !if "${MAINBINARYNAME}" != "connector-windows-standalone"
      !error "Standalone must not stop or overwrite a hosted Connector process"
    !endif
    !define NF_OTHER_APP "connector-windows.exe"
  !else
    !if "${PRODUCTNAME}" != "NarraFork Connector"
      !error "Hosted engine tiers must share the existing product identity"
    !endif
    !if "${MAINBINARYNAME}" != "connector-windows"
      !error "Unexpected hosted Connector executable"
    !endif
    !define NF_OTHER_APP "connector-windows-standalone.exe"
  !endif
  ; A custom install directory can collide even with separate product names.
  ; Both uninstallers own the same WebView2 loader and third-party notices.
  ${If} ${FileExists} "$INSTDIR\${NF_OTHER_APP}"
    DetailPrint "Setup stopped. $INSTDIR contains ${NF_OTHER_APP}."
    IfSilent +2 0
    MessageBox MB_OK|MB_ICONSTOP "Another edition of NarraFork Connector is installed in this folder. Choose a different folder for ${PRODUCTNAME}."
    SetErrorLevel 1603
    Abort
  ${EndIf}
  Push $R0
  Push $R1
  Push $R2
  !ifdef NF_BASELINE
    ; The Tauri WebView2 section precedes PREINSTALL. Both must be empty:
    ; its minimum-version option can call Edge Update even in skip mode.
    !if "${INSTALLWEBVIEW2MODE}" != ""
      !error "Baseline requires webviewInstallMode=skip"
    !endif
    !if "${MINIMUMWEBVIEW2VERSION}" != ""
      !error "Baseline must check the minimum locally, not with Edge Update"
    !endif
    ; Check the native OS, not the architecture of the NSIS stub/emulation layer.
    !if "${ARCH}" == "x64"
      !define NF_WEBVIEW2_OFFLINE_INSTALLER "MicrosoftEdgeWebView2RuntimeInstallerX64.exe"
      ${IfNot} ${IsNativeAMD64}
        Goto nf_wrong_arch
      ${EndIf}
    !else if "${ARCH}" == "arm64"
      !define NF_WEBVIEW2_OFFLINE_INSTALLER "MicrosoftEdgeWebView2RuntimeInstallerARM64.exe"
      ${IfNot} ${IsNativeARM64}
        Goto nf_wrong_arch
      ${EndIf}
    !else
      !error "Unsupported Baseline architecture"
    !endif
  !endif
  !insertmacro NF_CheckEngine
  StrCmp $R0 "present" nf_engine_ready
  !ifdef NF_BASELINE
    DetailPrint "Installing the included Microsoft WebView2 runtime for this user..."
    InitPluginsDir
    SetOutPath "$PLUGINSDIR"
    ClearErrors
    File "/oname=${NF_WEBVIEW2_OFFLINE_INSTALLER}" "${NF_RELEASE_INPUTS}\${NF_WEBVIEW2_OFFLINE_INSTALLER}"
    IfErrors nf_engine_unavailable
    ExecWait '"$PLUGINSDIR\${NF_WEBVIEW2_OFFLINE_INSTALLER}" /silent /install' $R1
    IfErrors nf_engine_unavailable
    DetailPrint "Microsoft WebView2 installer exit code: $R1"
    Delete "$PLUGINSDIR\${NF_WEBVIEW2_OFFLINE_INSTALLER}"
    StrCmp $R1 3010 nf_engine_reboot
    StrCmp $R1 1641 nf_engine_reboot
    StrCmp $R1 0 0 nf_engine_unavailable
    !insertmacro NF_CheckEngine
    StrCmp $R0 "present" nf_engine_ready nf_engine_unavailable
    nf_wrong_arch:
      DetailPrint "Incorrect Baseline architecture: ${ARCH}."
      IfSilent +2 0
      MessageBox MB_OK|MB_ICONSTOP "This Baseline is for ${ARCH}. Check Settings > System > About, then run the matching x64 or ARM64 Baseline."
      SetErrorLevel 1633
      Abort
    nf_engine_reboot:
      DetailPrint "Restart Windows, then rerun this Baseline."
      IfSilent +2 0
      MessageBox MB_OK|MB_ICONINFORMATION "Microsoft WebView2 requires a restart. Restart Windows, then rerun this Baseline."
      SetErrorLevel 3010
      Abort
    nf_engine_unavailable:
      DetailPrint "Offline setup stopped before copying Connector. Required WebView2: ${NF_MIN_ENGINE} or later."
      IfSilent +2 0
      MessageBox MB_OK|MB_ICONSTOP "WebView2 ${NF_MIN_ENGINE} or later is not available. Check free space and installation policy with your administrator, then rerun this Baseline."
      SetErrorLevel 1603
      Abort
  !else
    IfSilent nf_engine_unavailable 0
    MessageBox MB_YESNO|MB_DEFBUTTON2|MB_ICONQUESTION "Microsoft Edge WebView2 Runtime is required. Allow the Microsoft bootstrapper to download it now? Choose No to use the offline Baseline." IDYES nf_engine_consent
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
      DetailPrint "WebView2 unavailable. Extract the matching offline kit and run its Baseline installer."
      IfSilent +2 0
      MessageBox MB_OK|MB_ICONEXCLAMATION "Setup stopped. Extract the offline kit for your CPU architecture, then run its Baseline installer."
      SetErrorLevel 1
      Abort
  !endif
  nf_engine_ready:
    SetOutPath "$INSTDIR"
    Pop $R2
    Pop $R1
    Pop $R0
!macroend

!macro NSIS_HOOK_POSTINSTALL
  SetOutPath "$INSTDIR"
  File "/oname=WebView2Loader.dll" "${NF_RELEASE_INPUTS}\WebView2Loader.dll"
  File "/oname=THIRD-PARTY-NOTICES.txt" "${NF_RELEASE_INPUTS}\THIRD-PARTY-NOTICES.txt"
  !insertmacro NF_NotificationInstall
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro NF_NotificationUninstall
  Delete "$INSTDIR\WebView2Loader.dll"
  Delete "$INSTDIR\THIRD-PARTY-NOTICES.txt"
!macroend
