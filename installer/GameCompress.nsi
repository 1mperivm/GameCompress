Unicode true
!include "MUI2.nsh"
!include "x64.nsh"
!define VERSION "0.7.0"
!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\GameCompress"
Name "GameCompress"
OutFile "..\dist\0.7.0\GameCompress-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\GameCompress"
RequestExecutionLevel user
SetCompressor /SOLID lzma
Icon "GameCompress.ico"
UninstallIcon "GameCompress.ico"
VIProductVersion "0.7.0.0"
VIAddVersionKey "ProductName" "GameCompress"
VIAddVersionKey "FileDescription" "GameCompress Installer"
VIAddVersionKey "FileVersion" "0.7.0"
VIAddVersionKey "LegalCopyright" "GameCompress"
!define MUI_ABORTWARNING
!define MUI_ICON "GameCompress.ico"
!define MUI_UNICON "GameCompress.ico"
!define MUI_WELCOMEPAGE_TITLE "GameCompress"
!define MUI_WELCOMEPAGE_TEXT "Анализ и сжатие игр для Windows x64.$\r$\n$\r$\nВ комплект входят GameVault, GamePack и PresentMon. Установка для текущего пользователя не меняет игровые файлы. Автозапуск выключен по умолчанию."
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\GameCompress.exe"
!insertmacro MUI_PAGE_FINISH
!define MUI_UNCONFIRMPAGE_TEXT_TOP "Перед удалением восстановите игры в GVA через «Архивы» → «Вернуть обычную папку». Без GameCompress они не запустятся из архива. Сжатие Windows, архивы и профили сохранятся."
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "Russian"
Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "Нужна 64-разрядная Windows."
    Abort
  ${EndIf}
  FindWindow $0 "GameCompress.Desktop.01"
  StrCmp $0 0 +3
    MessageBox MB_ICONSTOP "Завершите GameCompress через меню в трее."
    Abort
FunctionEnd
Function un.onInit
  FindWindow $0 "GameCompress.Desktop.01"
  StrCmp $0 0 +3
    MessageBox MB_ICONSTOP "Завершите GameCompress через меню в трее."
    Abort
FunctionEnd
Section
  SetShellVarContext current
  SetOutPath "$INSTDIR"
  File "..\dist\0.7.0\GameCompress.exe"
  File "..\dist\0.7.0\GamePack.exe"
  File "..\dist\0.7.0\GameVault.exe"
  File "..\dist\0.7.0\PresentMon.exe"
  File "..\dist\0.7.0\PresentMon-LICENSE.txt"
  File "..\dist\0.7.0\NOTICE.txt"
  File "..\dist\0.7.0\README.txt"
  File "..\dist\0.7.0\LICENSE"
  File "..\dist\0.7.0\THIRD-PARTY.txt"
  File "GameCompress.ico"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$SMPROGRAMS\GameCompress.lnk" "$INSTDIR\GameCompress.exe" "" "$INSTDIR\GameCompress.ico"
  CreateShortcut "$DESKTOP\GameCompress.lnk" "$INSTDIR\GameCompress.exe" "" "$INSTDIR\GameCompress.ico"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "GameCompress"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\GameCompress.ico"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKCU "${UNINSTALL}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL}" "NoRepair" 1
SectionEnd
Section "Uninstall"
  SetShellVarContext current
  Delete "$SMPROGRAMS\GameCompress.lnk"
  Delete "$DESKTOP\GameCompress.lnk"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "GameCompress"
  DeleteRegKey HKCU "${UNINSTALL}"
  Delete "$INSTDIR\GameCompress.exe"
  Delete "$INSTDIR\GamePack.exe"
  Delete "$INSTDIR\GameVault.exe"
  Delete "$INSTDIR\GameCompress.ico"
  Delete "$INSTDIR\PresentMon.exe"
  Delete "$INSTDIR\PresentMon-LICENSE.txt"
  Delete "$INSTDIR\NOTICE.txt"
  Delete "$INSTDIR\README.txt"
  Delete "$INSTDIR\Uninstall.exe"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD-PARTY.txt"
  RMDir "$INSTDIR"
SectionEnd
