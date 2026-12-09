Unicode true
RequestExecutionLevel user
SetCompressor /SOLID lzma
!include "LogicLib.nsh"
!include "TextFunc.nsh"
!include "x64.nsh"
!include "${INVENTORY}"

!define PRODUCT_DIR "Workbench"
!define DATA_DIR "YangmaoWorkbenchData"
!define UNINSTALL_ID "YangmaoWorkbench"
!define PRODUCT_NAME "Yangmao Workbench"

Name "${PRODUCT_NAME} ${RELEASE_VERSION}"
OutFile "${OUTPUT_EXE}"
InstallDir "$LOCALAPPDATA\Programs\Yangmao\${PRODUCT_DIR}\versions\${RELEASE_VERSION}"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${UNINSTALL_ID}-${RELEASE_VERSION}"
!define WEBVIEW_KEY "Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
!define START_LINK "$SMPROGRAMS\${PRODUCT_NAME} ${RELEASE_VERSION}.lnk"

Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

!macro RefuseAlias path
    System::Call 'kernel32::GetFileAttributesW(w "${path}") i.r0'
    ${If} $0 != -1
        IntOp $0 $0 & 0x400
        ${If} $0 != 0
            MessageBox MB_OK|MB_ICONSTOP "Installation paths cannot contain junctions or symbolic links." /SD IDOK
            Abort
        ${EndIf}
    ${EndIf}
!macroend

!macro FixedDirectory
    SetShellVarContext current
    StrCpy $INSTDIR "$LOCALAPPDATA\Programs\Yangmao\${PRODUCT_DIR}\versions\${RELEASE_VERSION}"
    !insertmacro RefuseAlias "$LOCALAPPDATA\Programs"
    !insertmacro RefuseAlias "$LOCALAPPDATA\Programs\Yangmao"
    !insertmacro RefuseAlias "$LOCALAPPDATA\Programs\Yangmao\${PRODUCT_DIR}"
    !insertmacro RefuseAlias "$LOCALAPPDATA\Programs\Yangmao\${PRODUCT_DIR}\versions"
    !insertmacro RefuseAlias "$INSTDIR"
!macroend

Function .onInit
    ${IfNot} ${RunningX64}
        MessageBox MB_OK|MB_ICONSTOP "This installer requires Windows x64." /SD IDOK
        Abort
    ${EndIf}
    !insertmacro FixedDirectory
    System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR") i.r0'
    ${If} $0 != -1
        MessageBox MB_OK|MB_ICONSTOP "This version already has a program directory. Existing files will not be overwritten." /SD IDOK
        Abort
    ${EndIf}
FunctionEnd

Function WebViewVersion
    SetRegView 32
    ReadRegStr $0 HKCU "${WEBVIEW_KEY}" "pv"
    ${If} $0 == ""
    ${OrIf} $0 == "0.0.0.0"
        ReadRegStr $0 HKLM "${WEBVIEW_KEY}" "pv"
    ${EndIf}
FunctionEnd

Section "Workbench"
    Call WebViewVersion
    ${If} $0 == ""
    ${OrIf} $0 == "0.0.0.0"
        InitPluginsDir
        SetOutPath "$PLUGINSDIR"
        ; evergreen bootstrapper (~2MB) replaces the 281MB offline installer (slimming ruling).
        ; the bootstrapper pulls the runtime from Microsoft's CDN at install time;
        ; any failure must carry the manual download hint or the user gets a dead error.
        File "${INPUT_ROOT}\redist\MicrosoftEdgeWebview2Setup.exe"
        ExecWait '"$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe" /silent /install' $1
        Call WebViewVersion
        ${If} $0 == ""
        ${OrIf} $0 == "0.0.0.0"
            MessageBox MB_OK|MB_ICONSTOP "WebView2 Runtime is still unavailable (bootstrapper code $1). Install it manually from https://go.microsoft.com/fwlink/p/?LinkId=2124703 then run this installer again." /SD IDOK
            Abort
        ${EndIf}
    ${EndIf}
    SetOverwrite off
    !insertmacro InstallPayload
    SetOutPath "$INSTDIR"
    WriteUninstaller "$INSTDIR\Uninstall.exe"
    CreateShortCut "${START_LINK}" "$INSTDIR\yangmao-ops-shell.exe" "--installed"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${PRODUCT_NAME} ${RELEASE_VERSION}"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${RELEASE_VERSION}"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
    WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
    ${If} ${Errors}
        MessageBox MB_OK|MB_ICONSTOP "Could not finish installing this version." /SD IDOK
        Abort
    ${EndIf}
SectionEnd

Function un.onInit
    !insertmacro FixedDirectory
    !insertmacro VerifyPayloadDirectories
    ; During a local rollback the selected old core still uses this newer Reader.
    ClearErrors
    FileOpen $0 "$LOCALAPPDATA\${DATA_DIR}\local-rollback" r
    ${IfNot} ${Errors}
        FileRead $0 $1 64
        FileRead $0 $2 64
        FileClose $0
        ${TrimNewLines} "$1" $1
        ${TrimNewLines} "$2" $2
        ${If} $2 == "${RELEASE_VERSION}"
            ClearErrors
            FileOpen $0 "$LOCALAPPDATA\${DATA_DIR}\active-version" r
            ${IfNot} ${Errors}
                FileRead $0 $3 64
                FileClose $0
                ${TrimNewLines} "$3" $3
                ${If} $1 != ""
                ${AndIf} $3 == $1
                    MessageBox MB_OK|MB_ICONSTOP "This version supplies the Reader for the active workbench. Update before uninstalling it." /SD IDOK
                    Abort
                ${EndIf}
            ${EndIf}
        ${EndIf}
    ${EndIf}
    ClearErrors
FunctionEnd

Section "Uninstall"
    ClearErrors
    Delete "$INSTDIR\yangmao-ops-shell.exe"
    IfErrors 0 +3
        MessageBox MB_ICONSTOP "Close the workbench before uninstalling."
        Abort
    !insertmacro UninstallPayload
    Delete "${START_LINK}"
    DeleteRegKey HKCU "${UNINSTALL_KEY}"
    Delete "$INSTDIR\Uninstall.exe"
    RMDir "$INSTDIR"
SectionEnd
