Unicode True
!include "MUI2.nsh"
!include "FileFunc.nsh"

!ifndef APP_VERSION
  !define APP_VERSION "1.0.0"
!endif
!ifndef STAGE_DIR
  !define STAGE_DIR "..\release\stage"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "..\release\CodeBurn-Setup-${APP_VERSION}.exe"
!endif
!ifndef ICON_FILE
  !define ICON_FILE "..\..\app\build\widget-icon.ico"
!endif

Name "CodeBurn Live ${APP_VERSION}"
OutFile "${OUT_FILE}"
InstallDir "$PROGRAMFILES64\CodeBurn"
InstallDirRegKey HKCU "Software\CodeBurn" "InstallDir"
RequestExecutionLevel highest
SetCompressor /SOLID lzma
SetCompressorDictSize 32

!define MUI_ICON "${ICON_FILE}"
!define MUI_UNICON "${ICON_FILE}"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\CodeBurn.exe"
!define MUI_FINISHPAGE_RUN_TEXT "立即启动 CodeBurn Live"

Var AutoUpdateMode

Function .onInit
  StrCpy $AutoUpdateMode "0"
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "/AUTOUPDATE" $R1
  IfErrors +2
    StrCpy $AutoUpdateMode "1"
FunctionEnd

Function SkipInAutoUpdate
  StrCmp $AutoUpdateMode "1" 0 +2
    Abort
FunctionEnd

!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipInAutoUpdate
!insertmacro MUI_PAGE_WELCOME
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipInAutoUpdate
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipInAutoUpdate
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

VIProductVersion "${APP_VERSION}.0"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "ProductName" "CodeBurn Live"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "CompanyName" "CodeBurn Live Community (hcb1135)"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "FileDescription" "CodeBurn Live 原生极速安装程序"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "FileVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "ProductVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "LegalCopyright" "Based on CodeBurn (c) 2026 AgentSeal (MIT); Modified by hcb1135"

; 自动更新 (/AUTOUPDATE) 或静默覆盖升级 (/S) 完成后自动重新拉起新版 CodeBurn.exe
Function .onInstSuccess
  StrCmp $AutoUpdateMode "1" launch_updated
  IfSilent launch_updated done_launch
  launch_updated:
    Sleep 350
    Exec '"$INSTDIR\CodeBurn.exe" --updated'
  done_launch:
FunctionEnd

Section "CodeBurn Live 原生核心" SecMain
  SectionIn RO

  ; 自动更新模式完成后自动关闭进度窗口并触发 .onInstSuccess 重启新版
  StrCmp $AutoUpdateMode "1" 0 +2
    SetAutoClose true

  ; 停止正在运行的旧版 CodeBurn.exe（严禁使用 /T，否则会把由 CodeBurn.exe 拉起的安装程序子进程一并杀死！）
  DetailPrint "正在关闭运行中的 CodeBurn 进程..."
  Sleep 350
  nsExec::ExecToLog 'taskkill /F /IM CodeBurn.exe'
  Pop $0

  ; 轮询等待旧版 CodeBurn.exe 释放文件句柄（最多 3 秒），确保覆盖写入 100% 成功
  StrCpy $R2 0
  wait_unlock:
    Delete "$INSTDIR\CodeBurn.exe"
    IfFileExists "$INSTDIR\CodeBurn.exe" 0 unlocked
    IntOp $R2 $R2 + 1
    IntCmp $R2 12 unlocked
    Sleep 250
    Goto wait_unlock
  unlocked:

  SetOutPath "$INSTDIR"

  ; 清理旧版 Electron 残留的体积庞大二进制（如有）
  Delete "$INSTDIR\chrome_100_percent.pak"
  Delete "$INSTDIR\chrome_200_percent.pak"
  Delete "$INSTDIR\d3dcompiler_47.dll"
  Delete "$INSTDIR\dxcompiler.dll"
  Delete "$INSTDIR\dxil.dll"
  Delete "$INSTDIR\ffmpeg.dll"
  Delete "$INSTDIR\icudtl.dat"
  Delete "$INSTDIR\libEGL.dll"
  Delete "$INSTDIR\libGLESv2.dll"
  Delete "$INSTDIR\resources.pak"
  Delete "$INSTDIR\snapshot_blob.bin"
  Delete "$INSTDIR\v8_context_snapshot.bin"
  Delete "$INSTDIR\vk_swiftshader.dll"
  Delete "$INSTDIR\vk_swiftshader_icd.json"
  Delete "$INSTDIR\vulkan-1.dll"
  Delete "$INSTDIR\LICENSE.electron.txt"
  Delete "$INSTDIR\LICENSES.chromium.html"
  Delete "$INSTDIR\resources\app.asar"
  Delete "$INSTDIR\resources\elevate.exe"
  RMDir /r "$INSTDIR\locales"
  RMDir /r "$INSTDIR\resources\cli"

  ; 若上次运行残留内置 Web 面板的 node.exe 句柄，仅精确释放安装目录内的内置 node.exe（绝不误杀宿主机其他 Node 进程）
  Delete "$INSTDIR\resources\node\node.exe"
  IfFileExists "$INSTDIR\resources\node\node.exe" 0 node_unlocked
    DetailPrint "正在释放内置 Node 运行时进程..."
    nsExec::ExecToLog `powershell -NoProfile -NonInteractive -WindowStyle Hidden -Command "Get-Process node -ErrorAction SilentlyContinue | Where-Object { $$_.Path -eq '$INSTDIR\resources\node\node.exe' } | Stop-Process -Force"`
    Pop $0
    Sleep 300
    Delete "$INSTDIR\resources\node\node.exe"
  node_unlocked:
  RMDir /r "$INSTDIR\resources\node"

  ; 复制原生 CodeBurn.exe 与自包含 CLI / Web Dashboard 资源
  File /r "${STAGE_DIR}\*.*"

  ; 写入安装路径与卸载注册表
  WriteRegStr HKCU "Software\CodeBurn" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\CodeBurn" "Version" "${APP_VERSION}"

  WriteUninstaller "$INSTDIR\Uninstall CodeBurn.exe"

  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\CodeBurn" "DisplayName" "CodeBurn Live"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\CodeBurn" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\CodeBurn" "Publisher" "CodeBurn Live Community (hcb1135)"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\CodeBurn" "DisplayIcon" "$INSTDIR\CodeBurn.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\CodeBurn" "UninstallString" '"$INSTDIR\Uninstall CodeBurn.exe"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\CodeBurn" "InstallLocation" "$INSTDIR"
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\CodeBurn" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\CodeBurn" "NoRepair" 1

  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\CodeBurn" "EstimatedSize" "$0"

  ; 开始菜单与桌面快捷方式
  CreateDirectory "$SMPROGRAMS\CodeBurn"
  CreateShortcut "$SMPROGRAMS\CodeBurn\CodeBurn Live.lnk" "$INSTDIR\CodeBurn.exe" "" "$INSTDIR\CodeBurn.exe" 0
  CreateShortcut "$SMPROGRAMS\CodeBurn\卸载 CodeBurn Live.lnk" "$INSTDIR\Uninstall CodeBurn.exe"
  CreateShortcut "$DESKTOP\CodeBurn Live.lnk" "$INSTDIR\CodeBurn.exe" "" "$INSTDIR\CodeBurn.exe" 0

  ; 若原本已启用开机自启，同步更新至新版原生路径
  ReadRegStr $1 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "CodeBurn"
  StrCmp $1 "" +2
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "CodeBurn" '"$INSTDIR\CodeBurn.exe" --widget'
SectionEnd

Section "Uninstall"
  nsExec::ExecToLog 'taskkill /F /IM CodeBurn.exe'
  Pop $0
  Sleep 350

  Delete "$INSTDIR\resources\node\node.exe"
  IfFileExists "$INSTDIR\resources\node\node.exe" 0 un_node_unlocked
    nsExec::ExecToLog `powershell -NoProfile -NonInteractive -WindowStyle Hidden -Command "Get-Process node -ErrorAction SilentlyContinue | Where-Object { $$_.Path -eq '$INSTDIR\resources\node\node.exe' } | Stop-Process -Force"`
    Pop $0
    Sleep 300
  un_node_unlocked:

  Delete "$DESKTOP\CodeBurn Live.lnk"
  RMDir /r "$SMPROGRAMS\CodeBurn"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "CodeBurn"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\CodeBurn"
  DeleteRegKey HKCU "Software\CodeBurn"

  RMDir /r "$INSTDIR\resources"
  Delete "$INSTDIR\CodeBurn.exe"
  Delete "$INSTDIR\widget-icon.ico"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD_PARTY_NOTICES.md"
  Delete "$INSTDIR\Uninstall CodeBurn.exe"
  RMDir "$INSTDIR"
SectionEnd
