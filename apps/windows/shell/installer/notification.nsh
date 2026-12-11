!ifndef NF_NOTIFICATION_HOOKS
!define NF_NOTIFICATION_HOOKS
!ifdef NF_CONNECTOR_STANDALONE
  !define NF_TOAST_CLASS "{F8026E70-84F0-48C7-B5B8-01AE5E6F0C05}"
  !define NF_TOAST_AUMID "app.narrafork.connector.standalone"
!else
  !define NF_TOAST_CLASS "{6DAFD726-F00D-4025-8A44-C4D8C5FD7449}"
  !define NF_TOAST_AUMID "app.narrafork.connector"
!endif
!define NF_TOAST_COM "Software\Classes\CLSID\${NF_TOAST_CLASS}"
!define NF_TOAST_APP "Software\Classes\AppUserModelId\${NF_TOAST_AUMID}"

; Only remove registrations owned by this exact installation. Leave other
; Desktop Shell values under AppUserModelId intact (pinning, Jump Lists, etc).
!macro NF_NotificationRemove
  ReadRegStr $R1 HKCU64 "${NF_TOAST_COM}\LocalServer32" "ServerExecutable"
  ${If} $R1 == "$INSTDIR\${MAINBINARYNAME}.exe"
    DeleteRegValue HKCU64 "${NF_TOAST_COM}\LocalServer32" ""
    DeleteRegValue HKCU64 "${NF_TOAST_COM}\LocalServer32" "ServerExecutable"
    DeleteRegKey /ifempty HKCU64 "${NF_TOAST_COM}\LocalServer32"
    DeleteRegKey /ifempty HKCU64 "${NF_TOAST_COM}"
    ReadRegStr $R1 HKCU64 "${NF_TOAST_APP}" "CustomActivator"
    ${If} $R1 == "${NF_TOAST_CLASS}"
      DeleteRegValue HKCU64 "${NF_TOAST_APP}" "CustomActivator"
      DeleteRegValue HKCU64 "${NF_TOAST_APP}" "StartMenuShortcut"
      DeleteRegKey /ifempty HKCU64 "${NF_TOAST_APP}"
    ${EndIf}
  ${EndIf}
!macroend

!macro NF_NotificationInstall
  Push $R0
  Push $R1
  ; The Tauri installer creates the shortcut before its POSTINSTALL hook.
  StrCpy $R0 "$SMPROGRAMS\${PRODUCTNAME}.lnk"
  ${If} ${FileExists} "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk"
    StrCpy $R0 "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk"
  ${EndIf}
  ${If} ${FileExists} "$R0"
    ; Do not claim another app's COM registration or AUMID activator.
    ReadRegStr $R1 HKCU64 "${NF_TOAST_COM}\LocalServer32" ""
    ${If} $R1 == ""
    ${OrIf} $R1 == '"$INSTDIR\${MAINBINARYNAME}.exe" --nf-toast-com'
      ReadRegStr $R1 HKCU64 "${NF_TOAST_APP}" "CustomActivator"
      ${If} $R1 == ""
      ${OrIf} $R1 == "${NF_TOAST_CLASS}"
        WriteRegStr HKCU64 "${NF_TOAST_COM}\LocalServer32" "" '"$INSTDIR\${MAINBINARYNAME}.exe" --nf-toast-com'
        WriteRegStr HKCU64 "${NF_TOAST_COM}\LocalServer32" "ServerExecutable" "$INSTDIR\${MAINBINARYNAME}.exe"
        WriteRegStr HKCU64 "${NF_TOAST_APP}" "CustomActivator" "${NF_TOAST_CLASS}"
        WriteRegStr HKCU64 "${NF_TOAST_APP}" "StartMenuShortcut" "$R0"
        ClearErrors
        ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --nf-prepare-toast' $R1
        ${If} ${Errors}
        ${OrIf} $R1 != 0
          DetailPrint "Windows notification identity unavailable; the local inbox remains available."
          !insertmacro NF_NotificationRemove
        ${EndIf}
      ${EndIf}
    ${EndIf}
  ${EndIf}
  Pop $R1
  Pop $R0
!macroend

!macro NF_NotificationUninstall
  Push $R1
  ReadRegStr $R1 HKCU64 "${NF_TOAST_COM}\LocalServer32" "ServerExecutable"
  ${If} $R1 == "$INSTDIR\${MAINBINARYNAME}.exe"
    ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --nf-clear-toasts' $R1
    !insertmacro NF_NotificationRemove
  ${EndIf}
  Pop $R1
!macroend
!endif
