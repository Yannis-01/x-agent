; Minimal NSIS SFX Bootstrapper for CodeAgent Installer.
; All UX, environment checks, extraction, registry, PATH, shortcuts, and plugins live in Rust (codeagent-installer-ui.exe).

Unicode true
SetCompressor lzma
RequestExecutionLevel user
AutoCloseWindow true
ShowInstDetails nevershow

!include "LogicLib.nsh"
!include "FileFunc.nsh"
!ifndef OUTPUT_EXE
  !include "version.nsh"
!endif
!ifndef PAYLOAD_GLOB
  !define PAYLOAD_GLOB "${PAYLOAD_DIR}\*"
!endif

Name "${PRODUCT_NAME} ${PRODUCT_VERSION}"
OutFile "${OUTPUT_EXE}"
Icon "${ICON_PATH}"

VIProductVersion "${VI_VERSION}"
VIAddVersionKey "ProductName" "${PRODUCT_NAME}"
VIAddVersionKey "CompanyName" "${PRODUCT_PUBLISHER}"
VIAddVersionKey "FileDescription" "${PRODUCT_NAME} Installer"
VIAddVersionKey "FileVersion" "${PRODUCT_VERSION}"
VIAddVersionKey "ProductVersion" "${PRODUCT_VERSION}"
VIAddVersionKey "LegalCopyright" "Copyright (c) ${PRODUCT_PUBLISHER}"

!define WV2_CLIENT_GUID "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"

Var IsSilent

Function .onInit
  ${If} ${Silent}
    StrCpy $IsSilent "1"
  ${Else}
    StrCpy $IsSilent "0"
  ${EndIf}
  ; Always suppress NSIS built-in progress/wizard windows; Tauri WebView2 renders the GUI.
  SetSilent silent
FunctionEnd

Function EnsureWebView2
  ReadRegStr $0 HKLM "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\${WV2_CLIENT_GUID}" "pv"
  ${If} $0 != ""
    Return
  ${EndIf}
  ReadRegStr $0 HKLM "SOFTWARE\Microsoft\EdgeUpdate\Clients\${WV2_CLIENT_GUID}" "pv"
  ${If} $0 != ""
    Return
  ${EndIf}
  ReadRegStr $0 HKCU "SOFTWARE\Microsoft\EdgeUpdate\Clients\${WV2_CLIENT_GUID}" "pv"
  ${If} $0 != ""
    Return
  ${EndIf}

  MessageBox MB_ICONSTOP|MB_OK "Microsoft Edge WebView2 Runtime is required to run the ${PRODUCT_NAME} graphical installer.$\r$\nPlease install WebView2 Runtime or use /S for silent installation."
  SetErrorLevel 1
  Quit
FunctionEnd

Section "Main"
  ${If} $IsSilent != "1"
    Call EnsureWebView2
  ${EndIf}

  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File "${INSTALLER_UI_EXE}"
  SetOutPath "$PLUGINSDIR\payload"
  ; Payload archives (core.zip, components/*.zip) are already DEFLATE-compressed;
  ; skip redundant single-threaded LZMA re-compression over high-entropy ZIP data.
  SetCompress off
  File /r "${PAYLOAD_GLOB}"
  SetCompress auto
  SetOutPath "$PLUGINSDIR"

  StrCpy $R0 '--payload-dir "$PLUGINSDIR\payload"'
  ${If} $IsSilent == "1"
    StrCpy $R0 '$R0 --silent'
  ${EndIf}
  ${If} $INSTDIR != ""
    StrCpy $R0 '$R0 --install-dir "$INSTDIR"'
  ${EndIf}

  ${GetParameters} $R1
  ${If} $R1 != ""
    StrCpy $R0 '$R0 $R1'
  ${EndIf}

  ExecWait '"$PLUGINSDIR\codeagent-installer-ui.exe" $R0' $0
  SetOutPath "$TEMP"
  SetErrorLevel $0
SectionEnd
