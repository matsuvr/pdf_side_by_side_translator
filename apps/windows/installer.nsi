Unicode true

!include MUI2.nsh
!include WinVer.nsh
!include x64.nsh

!define PRODUCT "Offline PDF Translator"
!define EXE "offline-pdf-translator.exe"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Offline PDF Translator"

Name "${PRODUCT}"
OutFile "${SETUP_FILE}"
InstallDir "$LOCALAPPDATA\Programs\${PRODUCT}"
InstallDirRegKey HKCU "${UNINSTALL_KEY}" "InstallLocation"
RequestExecutionLevel user
SetCompressor zlib
BrandingText "Built with PLaMo"

VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=1033 "ProductName" "${PRODUCT}"
VIAddVersionKey /LANG=1033 "FileDescription" "${PRODUCT} Setup (Windows x64)"
VIAddVersionKey /LANG=1033 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=1033 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=1033 "LegalCopyright" "Copyright (c) Matsuvr and contributors"

!define MUI_ICON "..\..\resources\app-icon.ico"
!define MUI_UNICON "..\..\resources\app-icon.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${EXE}"
!define MUI_FINISHPAGE_RUN_NOTCHECKED
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Japanese"

LangString UnsupportedWindows ${LANG_ENGLISH} "This installer requires Windows 10 or later on an x64 PC."
LangString UnsupportedWindows ${LANG_JAPANESE} "このインストーラーには x64 版の Windows 10 以降が必要です。"
LangString ExistingFolder ${LANG_ENGLISH} "The installation folder is already in use. Check this folder before retrying:$\r$\n$INSTDIR"
LangString ExistingFolder ${LANG_JAPANESE} "インストール先のフォルダーは使用中です。次のフォルダーを確認してから、もう一度お試しください。$\r$\n$INSTDIR"
LangString SetupRunning ${LANG_ENGLISH} "Another setup or uninstall is already running."
LangString SetupRunning ${LANG_JAPANESE} "別のインストールまたはアンインストールが進行中です。"
LangString InstallFailed ${LANG_ENGLISH} "Setup could not install all files or register the app. Close the viewer and check the installation folder before trying again."
LangString InstallFailed ${LANG_JAPANESE} "ファイルの配置またはアプリの登録に失敗しました。ビューアーを閉じてインストール先を確認してから、もう一度お試しください。"
LangString UninstallFailed ${LANG_ENGLISH} "Some files could not be removed. Close the viewer and try again."
LangString UninstallFailed ${LANG_JAPANESE} "一部のファイルを削除できませんでした。ビューアーを閉じてから、もう一度お試しください。"

!macro LockSetup
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\Offline PDF Translator Setup") p .r0 ?e'
  Pop $1
  ${If} $0 == 0
  ${OrIf} $1 == 183 ; ERROR_ALREADY_EXISTS
    MessageBox MB_OK|MB_ICONSTOP "$(SetupRunning)" /SD IDOK
    Abort
  ${EndIf}
!macroend

Function .onInit
  ${IfNot} ${AtLeastWin10}
  ${OrIfNot} ${IsNativeAMD64}
    MessageBox MB_OK|MB_ICONSTOP "$(UnsupportedWindows)" /SD IDOK
    Abort
  ${EndIf}
  !insertmacro LockSetup

  ReadRegStr $0 HKCU "${UNINSTALL_KEY}" "InstallLocation"
  ${If} $0 != $INSTDIR
    ${If} $0 != ""
    ${OrIf} ${FileExists} "$INSTDIR\*.*"
      MessageBox MB_OK|MB_ICONSTOP "$(ExistingFolder)" /SD IDOK
      Abort
    ${EndIf}
  ${EndIf}
FunctionEnd

Section "${PRODUCT}"
  ClearErrors
  SetOutPath "$INSTDIR"
  !macro PayloadFile NAME
    File "${PLATFORM_PAYLOAD}\${NAME}"
  !macroend
  !include "${PAYLOAD_LIST}"
  !macroundef PayloadFile
  IfErrors failed

  WriteUninstaller "$INSTDIR\uninstall.exe"
  IfErrors failed
  CreateShortcut "$SMPROGRAMS\${PRODUCT}.lnk" "$INSTDIR\${EXE}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${PRODUCT}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\${EXE}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "URLInfoAbout" "https://github.com/matsuvr/pdf_side_by_side_translator"
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "EstimatedSize" ${SIZE_KIB}
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
  IfErrors failed installed
failed:
  Abort "$(InstallFailed)"
installed:
SectionEnd

Function un.onInit
  !insertmacro LockSetup
FunctionEnd

Section "Uninstall"
  ClearErrors
  !macro PayloadFile NAME
    Delete "$INSTDIR\${NAME}"
  !macroend
  !include "${PAYLOAD_LIST}"
  !macroundef PayloadFile
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONSTOP "$(UninstallFailed)" /SD IDOK
    SetErrorLevel 2
    Quit
  ${EndIf}

  Delete "$SMPROGRAMS\${PRODUCT}.lnk"
  Delete "$INSTDIR\uninstall.exe"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  RMDir "$INSTDIR"
SectionEnd
