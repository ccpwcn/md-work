; Per-user installer for 墨笺 (md-work).
;
; Build with:
;   cargo run -p xtask -- package
;   cargo run -p xtask -- installer
; or manually:
;   makensis /DVERSION=1.3.8 /DDIST=<workspace>\dist\md-work-1.3.8-win64 md-work.nsi
;
; Only HKCU is written and nothing is installed machine-wide, so no elevation
; is required. The app's own "用墨笺打开" verb (HKCU\Software\Classes) is left
; untouched here and can be (re)registered from Settings -> Windows.

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "nsDialogs.nsh"
!include "StrFunc.nsh"
${StrRep}

Var WORKSPACE_DIR
Var WORKSPACE_DIR_FIELD
Var APP_RUNNING
Var MCP_SERVICE_RUNNING
Var DELETE_USER_DATA
Var DELETE_USER_DATA_CHECKBOX

!ifndef VERSION
  !define VERSION "1.3.8"
!endif
!ifndef DIST
  !error "Pass /DDIST=<path to dist\md-work-<ver>-win64>"
!endif

!define APP_NAME "墨笺"
!define APP_SLUG "md-work"
!define APP_PUBLISHER "lidawei"
!define APP_EXE "md-work.exe"
!define APP_CLI "md-work-cli.exe"
!define APP_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\md-work"

Name "${APP_NAME} ${VERSION}"
OutFile "..\..\dist\md-work-${VERSION}-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\${APP_SLUG}"
InstallDirRegKey HKCU "Software\${APP_SLUG}" "InstallDir"
RequestExecutionLevel user
Unicode true
SetCompressor /SOLID lzma
BrandingText "${APP_NAME} ${VERSION}"

VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=2052 "ProductName" "${APP_NAME}"
VIAddVersionKey /LANG=2052 "FileDescription" "${APP_NAME} 安装程序"
VIAddVersionKey /LANG=2052 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=2052 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=2052 "LegalCopyright" "Copyright © 2026 ${APP_PUBLISHER}. MIT License."

!define MUI_ABORTWARNING
; setup.exe 用纸箱图标；卸载程序使用NSIS的默认图标。
!define MUI_ICON "..\..\assets\installer-icon.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "启动${APP_NAME}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
Page custom WorkspacePageCreate WorkspacePageLeave
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
UninstPage custom un.DataPageCreate un.DataPageLeave
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

LangString WS_TITLE ${LANG_SIMPCHINESE} "选择工作区"
LangString WS_TITLE ${LANG_ENGLISH} "Choose a workspace"
LangString WS_SUBTITLE ${LANG_SIMPCHINESE} "工作区是保存笔记本的文件夹，之后可以在应用里随时切换。"
LangString WS_SUBTITLE ${LANG_ENGLISH} "A workspace is the folder that holds your notebooks. You can switch it later in the app."
LangString WS_EXPLAIN ${LANG_SIMPCHINESE} "工作区就是磁盘上的一个普通文件夹：墨笺在它里面创建多个笔记本，每个笔记本用 Markdown 文件保存笔记。可以选择任意位置（如 D:\笔记），下次启动会自动打开上次使用的工作区。现有设置不会被覆盖。"
LangString WS_EXPLAIN ${LANG_ENGLISH} "A workspace is an ordinary folder. MoJiān creates notebooks inside it and keeps every note as a Markdown file. Pick any location (for example D:\notes); the last workspace opens automatically next time. Existing settings are never overwritten."
LangString WS_FOLDER ${LANG_SIMPCHINESE} "工作区文件夹："
LangString WS_FOLDER ${LANG_ENGLISH} "Workspace folder:"
LangString WS_BROWSE ${LANG_SIMPCHINESE} "浏览…"
LangString WS_BROWSE ${LANG_ENGLISH} "Browse…"
LangString WS_PICK ${LANG_SIMPCHINESE} "选择工作区文件夹"
LangString WS_PICK ${LANG_ENGLISH} "Select the workspace folder"
LangString APP_RUNNING_TEXT ${LANG_SIMPCHINESE} "检测到墨笺正在运行。$\r$\n必须先关闭正在运行的程序才能完成安装。$\r$\n$\r$\n是否结束这些进程并继续安装？"
LangString APP_RUNNING_TEXT ${LANG_ENGLISH} "MoJiān is still running.$\r$\nThe running processes must be closed before the installation can finish.$\r$\n$\r$\nClose them and continue?"
LangString MCP_RUNNING_TEXT ${LANG_SIMPCHINESE} "检测到墨笺主程序或 MCP 服务（md-work-cli.exe）正在运行。$\r$\n必须先关闭正在运行的程序才能完成安装。$\r$\n$\r$\n是否结束这些进程并继续安装？"
LangString MCP_RUNNING_TEXT ${LANG_ENGLISH} "MoJiān or its MCP service (md-work-cli.exe) is still running.$\r$\nThe running processes must be closed before the installation can finish.$\r$\n$\r$\nClose them and continue?"
LangString UN_APP_RUNNING_TEXT ${LANG_SIMPCHINESE} "检测到墨笺正在运行。$\r$\n必须先关闭正在运行的程序才能完成卸载。$\r$\n$\r$\n是否结束这些进程并继续卸载？"
LangString UN_APP_RUNNING_TEXT ${LANG_ENGLISH} "MoJiān is still running.$\r$\nThe running processes must be closed before the uninstall can finish.$\r$\n$\r$\nClose them and continue?"
LangString UN_MCP_RUNNING_TEXT ${LANG_SIMPCHINESE} "检测到墨笺主程序或 MCP 服务（md-work-cli.exe）正在运行。$\r$\n必须先关闭正在运行的程序才能完成卸载。$\r$\n$\r$\n是否结束这些进程并继续卸载？"
LangString UN_MCP_RUNNING_TEXT ${LANG_ENGLISH} "MoJiān or its MCP service (md-work-cli.exe) is still running.$\r$\nThe running processes must be closed before the uninstall can finish.$\r$\n$\r$\nClose them and continue?"
LangString RESTARTED_TEXT ${LANG_SIMPCHINESE} "程序或 MCP 服务仍被占用（可能被 AI 客户端重新启动）。$\r$\n请先在该客户端中关闭墨笺 MCP 连接，然后重新运行安装程序。"
LangString RESTARTED_TEXT ${LANG_ENGLISH} "The app or MCP service is still running (it may have been restarted by an AI client).$\r$\nClose the MoJiān MCP connection in that client, then run the installer again."
LangString UN_RESTARTED_TEXT ${LANG_SIMPCHINESE} "程序或 MCP 服务仍被占用（可能被 AI 客户端重新启动）。$\r$\n请先在该客户端中关闭墨笺 MCP 连接，然后重新运行卸载程序。"
LangString UN_RESTARTED_TEXT ${LANG_ENGLISH} "The app or MCP service is still running (it may have been restarted by an AI client).$\r$\nClose the MoJiān MCP connection in that client, then run the uninstaller again."
LangString REPLACE_FAILED_TEXT ${LANG_SIMPCHINESE} "旧程序文件仍被占用，无法完成替换（可能被 AI 客户端重新启动）。$\r$\n请先在该客户端中关闭墨笺 MCP 连接，然后重新运行安装程序。"
LangString REPLACE_FAILED_TEXT ${LANG_ENGLISH} "The old program files are still locked and cannot be replaced (they may have been restarted by an AI client).$\r$\nClose the MoJiān MCP connection in that client, then run the installer again."
LangString UN_DATA_TITLE ${LANG_SIMPCHINESE} "卸载选项"
LangString UN_DATA_TITLE ${LANG_ENGLISH} "Uninstall options"
LangString UN_DATA_SUBTITLE ${LANG_SIMPCHINESE} "选择卸载时要保留哪些数据"
LangString UN_DATA_SUBTITLE ${LANG_ENGLISH} "Choose what to keep when uninstalling"
LangString UN_DATA_EXPLAIN ${LANG_SIMPCHINESE} "默认仅卸载程序，保留设置、会话、日志、缓存、MCP 授权与审计记录，方便重新安装后继续使用。$\r$\n勾选后将同时删除这些应用数据。"
LangString UN_DATA_EXPLAIN ${LANG_ENGLISH} "By default only the program is removed. Settings, sessions, logs, cache, MCP grants and audit records are kept for a future reinstall.$\r$\nCheck the box to remove this application data as well."
LangString UN_DATA_CHECK ${LANG_SIMPCHINESE} "同时删除用户工作数据（不会删除笔记文档和工作区）"
LangString UN_DATA_CHECK ${LANG_ENGLISH} "Also delete user application data (note documents and workspaces are never deleted)"

Function .onInit
  SetShellVarContext current
  StrCpy $WORKSPACE_DIR "$DOCUMENTS\md-work"
  Call CheckRunningApp
FunctionEnd

; 安装前检查主程序 / CLI（含 MCP 服务）是否仍在运行。用户在交互安装里做选择；
; /S 静默安装无人应答，此时直接结束进程，保证无人值守安装能完成。
Function CheckRunningApp
  Call IsMcpServiceRunning
  IfSilent check_silent 0
  Call IsAppRunning
  ${If} $APP_RUNNING == "1"
  ${OrIf} $MCP_SERVICE_RUNNING == "1"
    ${If} $MCP_SERVICE_RUNNING == "1"
      MessageBox MB_YESNO|MB_ICONQUESTION "$(MCP_RUNNING_TEXT)" IDYES stop_running IDNO keep_running
    ${Else}
      MessageBox MB_YESNO|MB_ICONQUESTION "$(APP_RUNNING_TEXT)" IDYES stop_running IDNO keep_running
    ${EndIf}
  ${EndIf}
  Return

stop_running:
  Call KillAppProcesses
  Return

keep_running:
  Abort

check_silent:
  Call IsAppRunning
  ${If} $APP_RUNNING == "1"
  ${OrIf} $MCP_SERVICE_RUNNING == "1"
    Call KillAppProcesses
  ${EndIf}
FunctionEnd

; `tasklist` 即使没有匹配进程也会成功返回，所以用 findstr 的退出码判断。
Function IsAppRunning
  StrCpy $APP_RUNNING "0"
  nsExec::ExecToStack 'cmd /C tasklist /NH /FI "IMAGENAME eq ${APP_EXE}" | findstr /I /C:"${APP_EXE}"'
  Pop $0
  Pop $1
  ${If} $0 == 0
    StrCpy $APP_RUNNING "1"
    Return
  ${EndIf}
  nsExec::ExecToStack 'cmd /C tasklist /NH /FI "IMAGENAME eq ${APP_CLI}" | findstr /I /C:"${APP_CLI}"'
  Pop $0
  Pop $1
  ${If} $0 == 0
    StrCpy $APP_RUNNING "1"
  ${EndIf}
FunctionEnd

; MCP 服务由 CLI 承载（md-work-cli.exe mcp serve），按命令行单独识别，
; 这样提示可以明确告诉用户 MCP 服务也在被结束的行列。
Function IsMcpServiceRunning
  StrCpy $MCP_SERVICE_RUNNING "0"
  nsExec::ExecToStack "powershell -NoProfile -NonInteractive -Command $\"Get-CimInstance Win32_Process | Where-Object { $$_.Name -eq '${APP_CLI}' -and $$_.CommandLine -match 'mcp\s+serve' } | Select-Object -ExpandProperty ProcessId$\""
  Pop $0
  Pop $1
  ${If} $0 == 0
  ${AndIf} $1 != ""
    StrCpy $MCP_SERVICE_RUNNING "1"
  ${EndIf}
FunctionEnd

Function KillAppProcesses
  nsExec::Exec 'taskkill /F /T /IM ${APP_EXE}'
  Pop $0
  ; md-work-cli.exe 同时承载 MCP 服务（mcp serve），一并结束。
  nsExec::Exec 'taskkill /F /T /IM ${APP_CLI}'
  Pop $0
FunctionEnd

; stdio MCP 服务由 AI 客户端拉起，可能在 .onInit 结束后被自动重启。
; 先结束进程，再删除旧 EXE：文件一旦被删除，客户端此刻再拉起进程也只会
; 拿到不存在的路径，不会重新锁定目标文件。随后安装程序用 .new 临时文件
; 改名到位，把“结束进程 → 删除 → 改名”压缩到一个很短的临界区。
Function EnsureAppProcessesStopped
  StrCpy $R0 "0"
retry_kill:
  Call KillAppProcesses
  Sleep 200
  Call IsMcpServiceRunning
  Call IsAppRunning
  ${If} $APP_RUNNING == "0"
  ${AndIf} $MCP_SERVICE_RUNNING == "0"
    Delete "$INSTDIR\${APP_EXE}"
    Delete "$INSTDIR\${APP_CLI}"
    ${IfNot} ${FileExists} "$INSTDIR\${APP_EXE}"
      ${IfNot} ${FileExists} "$INSTDIR\${APP_CLI}"
        Return
      ${EndIf}
    ${EndIf}
  ${EndIf}
  IntOp $R0 $R0 + 1
  ${If} $R0 < 12
    Goto retry_kill
  ${EndIf}
  IfSilent silent_abort 0
  MessageBox MB_OK|MB_ICONSTOP "$(RESTARTED_TEXT)"
silent_abort:
  Abort
FunctionEnd

Function WorkspacePageCreate
  !insertmacro MUI_HEADER_TEXT "$(WS_TITLE)" "$(WS_SUBTITLE)"
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    Abort
  ${EndIf}

  ${NSD_CreateLabel} 0 0 100% 44u "$(WS_EXPLAIN)"
  Pop $0
  ${NSD_CreateLabel} 0 52u 100% 10u "$(WS_FOLDER)"
  Pop $0
  ${NSD_CreateText} 0 64u 78% 14u "$WORKSPACE_DIR"
  Pop $WORKSPACE_DIR_FIELD
  ${NSD_CreateBrowseButton} 80% 64u 20% 14u "$(WS_BROWSE)"
  Pop $0
  ${NSD_OnClick} $0 WorkspacePageBrowse

  nsDialogs::Show
FunctionEnd

Function WorkspacePageBrowse
  Pop $0 ; control HWND pushed by NSD_OnClick
  ${NSD_GetText} $WORKSPACE_DIR_FIELD $0
  nsDialogs::SelectFolderDialog "$(WS_PICK)" "$0"
  Pop $1
  ${If} $1 != error
    ${NSD_SetText} $WORKSPACE_DIR_FIELD "$1"
  ${EndIf}
FunctionEnd

Function WorkspacePageLeave
  ${NSD_GetText} $WORKSPACE_DIR_FIELD $WORKSPACE_DIR
  ${StrRep} $WORKSPACE_DIR "$WORKSPACE_DIR" "$\"" ""
  ${If} $WORKSPACE_DIR == ""
    StrCpy $WORKSPACE_DIR "$DOCUMENTS\md-work"
  ${EndIf}
FunctionEnd

Function un.onInit
  SetShellVarContext current
  StrCpy $DELETE_USER_DATA "0"
  Call un.CheckRunningApp
FunctionEnd

Function un.DataPageCreate
  !insertmacro MUI_HEADER_TEXT "$(UN_DATA_TITLE)" "$(UN_DATA_SUBTITLE)"
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    Abort
  ${EndIf}

  ${NSD_CreateLabel} 0 0 100% 48u "$(UN_DATA_EXPLAIN)"
  Pop $0
  ${NSD_CreateCheckBox} 0 56u 100% 16u "$(UN_DATA_CHECK)"
  Pop $DELETE_USER_DATA_CHECKBOX
  ${NSD_SetState} $DELETE_USER_DATA_CHECKBOX $DELETE_USER_DATA

  nsDialogs::Show
FunctionEnd

Function un.DataPageLeave
  ${NSD_GetState} $DELETE_USER_DATA_CHECKBOX $DELETE_USER_DATA
FunctionEnd

; 卸载前同样检查主程序与 MCP 服务（md-work-cli.exe mcp serve），
; 否则文件被占用会导致卸载失败。交互卸载让用户选择，/S 静默卸载直接结束。
Function un.CheckRunningApp
  Call un.IsMcpServiceRunning
  IfSilent un.check_silent 0
  Call un.IsAppRunning
  ${If} $APP_RUNNING == "1"
  ${OrIf} $MCP_SERVICE_RUNNING == "1"
    ${If} $MCP_SERVICE_RUNNING == "1"
      MessageBox MB_YESNO|MB_ICONQUESTION "$(UN_MCP_RUNNING_TEXT)" IDYES un.stop_running IDNO un.keep_running
    ${Else}
      MessageBox MB_YESNO|MB_ICONQUESTION "$(UN_APP_RUNNING_TEXT)" IDYES un.stop_running IDNO un.keep_running
    ${EndIf}
  ${EndIf}
  Return

un.stop_running:
  Call un.KillAppProcesses
  Return

un.keep_running:
  Abort

un.check_silent:
  Call un.IsAppRunning
  ${If} $APP_RUNNING == "1"
  ${OrIf} $MCP_SERVICE_RUNNING == "1"
    Call un.KillAppProcesses
  ${EndIf}
FunctionEnd

; `tasklist` 即使没有匹配进程也会成功返回，所以用 findstr 的退出码判断。
Function un.IsAppRunning
  StrCpy $APP_RUNNING "0"
  nsExec::ExecToStack 'cmd /C tasklist /NH /FI "IMAGENAME eq ${APP_EXE}" | findstr /I /C:"${APP_EXE}"'
  Pop $0
  Pop $1
  ${If} $0 == 0
    StrCpy $APP_RUNNING "1"
    Return
  ${EndIf}
  nsExec::ExecToStack 'cmd /C tasklist /NH /FI "IMAGENAME eq ${APP_CLI}" | findstr /I /C:"${APP_CLI}"'
  Pop $0
  Pop $1
  ${If} $0 == 0
    StrCpy $APP_RUNNING "1"
  ${EndIf}
FunctionEnd

; MCP 服务由 CLI 承载，按命令行单独识别，提示里会明确列出。
Function un.IsMcpServiceRunning
  StrCpy $MCP_SERVICE_RUNNING "0"
  nsExec::ExecToStack "powershell -NoProfile -NonInteractive -Command $\"Get-CimInstance Win32_Process | Where-Object { $$_.Name -eq '${APP_CLI}' -and $$_.CommandLine -match 'mcp\s+serve' } | Select-Object -ExpandProperty ProcessId$\""
  Pop $0
  Pop $1
  ${If} $0 == 0
  ${AndIf} $1 != ""
    StrCpy $MCP_SERVICE_RUNNING "1"
  ${EndIf}
FunctionEnd

Function un.KillAppProcesses
  nsExec::Exec 'taskkill /F /T /IM ${APP_EXE}'
  Pop $0
  ; md-work-cli.exe 同时承载 MCP 服务（mcp serve），一并结束。
  nsExec::Exec 'taskkill /F /T /IM ${APP_CLI}'
  Pop $0
FunctionEnd

Function un.EnsureAppProcessesStopped
  StrCpy $R0 "0"
un.retry_kill:
  Call un.KillAppProcesses
  Sleep 300
  Call un.IsMcpServiceRunning
  Call un.IsAppRunning
  ${If} $APP_RUNNING == "0"
  ${AndIf} $MCP_SERVICE_RUNNING == "0"
    Return
  ${EndIf}
  IntOp $R0 $R0 + 1
  ${If} $R0 < 8
    Goto un.retry_kill
  ${EndIf}
  IfSilent un.silent_abort 0
  MessageBox MB_OK|MB_ICONSTOP "$(UN_RESTARTED_TEXT)"
un.silent_abort:
  Abort
FunctionEnd

Section "主程序" SEC_MAIN
  SetOutPath "$INSTDIR"
  ; 先把新 EXE 写成临时文件：复制 50+ MB 期间旧进程仍在运行也没关系，
  ; 真正要求目标文件不被占用的只有最后的删除与改名两步。
  Delete "$INSTDIR\${APP_EXE}.new"
  Delete "$INSTDIR\${APP_CLI}.new"
  File "/oname=${APP_EXE}.new" "${DIST}\${APP_EXE}"
  File "/oname=${APP_CLI}.new" "${DIST}\${APP_CLI}"
  ; 结束旧进程并删除旧 EXE，再把临时文件改名到位。
  Call EnsureAppProcessesStopped
  ClearErrors
  Rename "$INSTDIR\${APP_EXE}.new" "$INSTDIR\${APP_EXE}"
  IfErrors replace_failed
  ClearErrors
  Rename "$INSTDIR\${APP_CLI}.new" "$INSTDIR\${APP_CLI}"
  IfErrors replace_failed
  ; 官方发布文档升级前先去掉旧副本的只读属性，否则 File 覆盖可能失败。
  ${If} ${FileExists} "$INSTDIR\changelog.md"
    SetFileAttributes "$INSTDIR\changelog.md" NORMAL
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\mcp.md"
    SetFileAttributes "$INSTDIR\mcp.md" NORMAL
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\欢迎使用墨笺.md"
    SetFileAttributes "$INSTDIR\欢迎使用墨笺.md" NORMAL
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\墨笺-html-子集.md"
    SetFileAttributes "$INSTDIR\墨笺-html-子集.md" NORMAL
  ${EndIf}
  File "${DIST}\changelog.md"
  File "${DIST}\mcp.md"
  File "${DIST}\欢迎使用墨笺.md"
  File "${DIST}\墨笺-html-子集.md"
  ; 安装目录里的四份官方文档设为只读；应用内还会用 SHA-256 校验，
  ; 并始终以只读预览模式显示程序内置的权威版本。
  SetFileAttributes "$INSTDIR\changelog.md" READONLY
  SetFileAttributes "$INSTDIR\mcp.md" READONLY
  SetFileAttributes "$INSTDIR\欢迎使用墨笺.md" READONLY
  SetFileAttributes "$INSTDIR\墨笺-html-子集.md" READONLY
  SetOutPath "$INSTDIR\licenses"
  File "${DIST}\LICENSE"
  File "${DIST}\THIRD-PARTY-NOTICES.md"

  WriteUninstaller "$INSTDIR\uninstall.exe"

  WriteRegStr HKCU "Software\${APP_SLUG}" "InstallDir" "$INSTDIR"

  ; First run only: hand the chosen workspace to the app as a Unicode-safe
  ; registry hint (the app reads it while its config has no workspace root).
  ; Upgrades keep whatever the app already stored in config/runtime.toml or the
  ; legacy config.json.
  ${IfNot} ${FileExists} "$LOCALAPPDATA\md-work\config\runtime.toml"
  ${AndIfNot} ${FileExists} "$LOCALAPPDATA\md-work\config.json"
    WriteRegStr HKCU "Software\${APP_SLUG}" "WorkspaceRoot" "$WORKSPACE_DIR"
  ${EndIf}

  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}"
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk" "$INSTDIR\uninstall.exe"
  CreateShortcut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}"

  WriteRegStr HKCU "${APP_KEY}" "DisplayName" "${APP_NAME} ${APP_SLUG} ${VERSION}"
  WriteRegStr HKCU "${APP_KEY}" "DisplayVersion" "${VERSION}"

  WriteRegStr HKCU "${APP_KEY}" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr HKCU "${APP_KEY}" "DisplayIcon" "$INSTDIR\${APP_EXE}"
  WriteRegStr HKCU "${APP_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${APP_KEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegStr HKCU "${APP_KEY}" "QuietUninstallString" "$\"$INSTDIR\uninstall.exe$\" /S"
  WriteRegDWORD HKCU "${APP_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${APP_KEY}" "NoRepair" 1

  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${APP_KEY}" "EstimatedSize" "$0"
  Goto main_done
replace_failed:
  IfSilent replace_failed_silent 0
  MessageBox MB_OK|MB_ICONSTOP "$(REPLACE_FAILED_TEXT)"
replace_failed_silent:
  Abort
main_done:
SectionEnd

Section "Uninstall"
  ; 删除可执行文件前再确认一次，避免被 AI 客户端重启的 MCP 服务占用文件。
  Call un.EnsureAppProcessesStopped
  Delete "$DESKTOP\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"

  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\${APP_CLI}"
  ${If} ${FileExists} "$INSTDIR\changelog.md"
    SetFileAttributes "$INSTDIR\changelog.md" NORMAL
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\mcp.md"
    SetFileAttributes "$INSTDIR\mcp.md" NORMAL
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\欢迎使用墨笺.md"
    SetFileAttributes "$INSTDIR\欢迎使用墨笺.md" NORMAL
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\墨笺-html-子集.md"
    SetFileAttributes "$INSTDIR\墨笺-html-子集.md" NORMAL
  ${EndIf}
  Delete "$INSTDIR\changelog.md"
  Delete "$INSTDIR\mcp.md"
  Delete "$INSTDIR\欢迎使用墨笺.md"
  Delete "$INSTDIR\墨笺-html-子集.md"
  Delete "$INSTDIR\uninstall.exe"
  RMDir /r "$INSTDIR\licenses"
  RMDir "$INSTDIR"

  DeleteRegKey HKCU "${APP_KEY}"
  DeleteRegKey HKCU "Software\${APP_SLUG}"

  ${If} $DELETE_USER_DATA == "1"
    ; Application data only. Never touch the workspace root, notebooks or
    ; Markdown documents, even when the user asks to clean up user data.
    RMDir /r "$LOCALAPPDATA\md-work"
    RMDir /r "$PROFILE\.config\md-work"
  ${EndIf}
  ; Notes, workspaces and the per-user file association stay in place on
  ; purpose: reinstalling picks them up again.
SectionEnd
