Unicode true
!include "MUI2.nsh"
!include "x64.nsh"
!define VERSION "0.10.0-dev"
!define DOKAN_DIR "..\dist\${VERSION}\Optional\Dokan"
!if /FileExists "${DOKAN_DIR}\Dokan_x64.msi"
  !define BUNDLE_DOKAN
!endif
!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\GameCompress"
Name "GameCompress"
OutFile "..\dist\0.10.0-dev\GameCompress-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\GameCompress"
RequestExecutionLevel user
SetCompressor /SOLID lzma
Icon "GameCompress.ico"
UninstallIcon "GameCompress.ico"
VIProductVersion "0.10.0.0"
VIAddVersionKey "ProductName" "GameCompress"
VIAddVersionKey "FileDescription" "GameCompress Installer"
VIAddVersionKey "FileVersion" "0.10.0-dev"
VIAddVersionKey "LegalCopyright" "GameCompress"
!define MUI_ABORTWARNING
!define MUI_ICON "GameCompress.ico"
!define MUI_UNICON "GameCompress.ico"
!define MUI_WELCOMEPAGE_TITLE "GameCompress"
!define MUI_WELCOMEPAGE_TEXT "Анализ и сжатие игр для Windows x64.$\r$\n$\r$\nДля запуска игр из GVA требуется драйвер Dokan. Установите его один раз через «Настройки» в GameCompress. Упаковка и восстановление доступны без драйвера.$\r$\n$\r$\nАвтозапуск по умолчанию выключен."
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
  File "..\dist\0.10.0-dev\GameCompress.exe"
  File "..\dist\0.10.0-dev\GamePack.exe"
  File "..\dist\0.10.0-dev\GameVault.exe"
  File "..\dist\0.10.0-dev\PresentMon.exe"
  File "..\dist\0.10.0-dev\PresentMon-LICENSE.txt"
  File "..\dist\0.10.0-dev\NOTICE.txt"
  File "..\dist\0.10.0-dev\README.txt"
  File "..\dist\0.10.0-dev\LICENSE"
  File "..\dist\0.10.0-dev\THIRD-PARTY.txt"
  File "GameCompress.ico"
!ifdef BUNDLE_DOKAN
  SetOutPath "$INSTDIR\Optional\Dokan"
  File "${DOKAN_DIR}\README.txt"
  File "${DOKAN_DIR}\license.lgpl.txt"
  File "${DOKAN_DIR}\license.mit.txt"
  File "${DOKAN_DIR}\Dokan_x64.msi"
  SetOutPath "$INSTDIR"
!endif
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
!ifdef BUNDLE_DOKAN
  Delete "$INSTDIR\Optional\Dokan\Dokan_x64.msi"
  Delete "$INSTDIR\Optional\Dokan\README.txt"
  Delete "$INSTDIR\Optional\Dokan\license.lgpl.txt"
  Delete "$INSTDIR\Optional\Dokan\license.mit.txt"
  RMDir "$INSTDIR\Optional\Dokan"
  RMDir "$INSTDIR\Optional"
!endif
  RMDir "$INSTDIR"
SectionEnd
