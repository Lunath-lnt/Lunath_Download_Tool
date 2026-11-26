; ─────────────────────────────────────────────────────────────────────────────
;  Lunath Download Tool —— 安装程序（NSIS 3.x）
;
;  为什么用 NSIS 而不是自解压/自绘安装器：
;    · 安装向导、许可协议页、组件勾选、快捷方式、卸载项都是成熟标准行为，
;      用户装过任何一个 Windows 软件都认识它，不会以为是可疑程序；
;    · 卸载器由 NSIS 生成并注册到「应用和功能」，可静默卸载；
;    · 主程序 exe 直接压缩内嵌，安装器本身即完整安装包（不再需要旁边放 payload）。
;
;  编译（由 scripts/build-release.mjs 调用）：
;    makensis /DBUILD_DIR=<暂存目录> installer.nsi
; ─────────────────────────────────────────────────────────────────────────────

Unicode true
SetCompressor /SOLID lzma
RequestExecutionLevel user

!include "MUI2.nsh"
!include "nsDialogs.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "WinMessages.nsh"

!define APP_NAME      "Lunath Download Tool"
!define APP_VERSION   "1.3.0-BETA2"
!define APP_PUBLISHER "Lunath"
!define APP_EXE       "Lunath Download Tool.exe"
!define APP_ID        "LunathDownloadTool"
!define UNINST_KEY    "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}"

!ifndef BUILD_DIR
  !define BUILD_DIR "build"
!endif
!ifndef INSTALLER_ICON
  !define INSTALLER_ICON "installer.ico"
!endif

Name "${APP_NAME} ${APP_VERSION}"
BrandingText "${APP_NAME} ${APP_VERSION} · GPL-3.0-only"
OutFile "${BUILD_DIR}\..\out\installer.exe"
InstallDir "$LOCALAPPDATA\Programs\${APP_NAME}"
InstallDirRegKey HKCU "Software\${APP_ID}" "InstallDir"
VIProductVersion "1.0.0.0"
VIAddVersionKey "ProductName"     "${APP_NAME}"
VIAddVersionKey "FileDescription" "${APP_NAME} 安装程序"
VIAddVersionKey "FileVersion"     "${APP_VERSION}"
VIAddVersionKey "ProductVersion"  "${APP_VERSION}"
VIAddVersionKey "CompanyName"     "${APP_PUBLISHER}"
VIAddVersionKey "LegalCopyright"  "Copyright (C) 2026 Lunath · GPL-3.0-only"

; ── 界面 ──────────────────────────────────────────────────────────────────
!define MUI_ICON   "${INSTALLER_ICON}"
!define MUI_UNICON "${INSTALLER_ICON}"
!define MUI_ABORTWARNING

!define MUI_WELCOMEPAGE_TITLE "${APP_NAME} ${APP_VERSION} 安装向导"
!define MUI_WELCOMEPAGE_TEXT "本向导将把 ${APP_NAME} ${APP_VERSION} 安装到你的电脑。$\r$\n$\r$\n本程序是依据 GNU General Public License v3.0（GPL-3.0-only）发布的自由软件，下载引擎中含 AGPL-3.0 授权的第三方文件，详见下一頁的《使用协议》与安装后的 NOTICE。$\r$\n$\r$\n点「下一步」继续。"
!define MUI_LICENSEPAGE_TEXT_TOP "请阅读并接受《最终用户使用协议》。本协议不替代、不缩减 GPL-3.0 授予你的任何权利。"
!define MUI_LICENSEPAGE_TEXT_BOTTOM "接受协议后才能继续安装；不接受请点「取消」。"
!define MUI_LICENSEPAGE_BUTTON "我接受"
!define MUI_COMPONENTSPAGE_SMALLDESC
!define MUI_DIRECTORYPAGE_TEXT_TOP "选择安装位置。默认装到当前用户目录，不需要管理员权限。"
!define MUI_INSTFILESPAGE_COLORS "FFFFFF 000000"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "立即运行 ${APP_NAME}"
!define MUI_FINISHPAGE_LINK "查看《最终用户使用协议》与开源许可说明"
!define MUI_FINISHPAGE_LINK_LOCATION "$INSTDIR\文档\使用协议.txt"
!define MUI_FINISHPAGE_TEXT "${APP_NAME} ${APP_VERSION} 已安装完成。$\r$\n$\r$\n桌面与开始菜单快捷方式可在上一步取消勾选。$\r$\n程序内的《设置》页可把「退出时」改为最小化到托盘。$\r$\n卸载请到「设置 → 应用 → 已安装的应用」，或运行安装目录下的 uninstall.exe。"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${BUILD_DIR}\LICENSE.txt"
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
Page custom AboutPageCreate AboutPageLeave
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"

; ── 安装前检查：程序正在运行就先让用户关掉 ────────────────────────────────
Function .onInit
recheck_main:
  nsExec::ExecToStack 'tasklist /FI "IMAGENAME eq ${APP_EXE}" /NH'
  Pop $0
  Pop $1
  StrCmp $1 "*${APP_EXE}*" main_running main_ok
main_running:
  ; 静默安装（/S）时不能弹窗，否则自动化与批量部署会被卡住
  IfSilent silent_abort_main
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "${APP_NAME} 正在运行。$\r$\n$\r$\n请先关闭它（含托盘中的图标），再点「重试」继续安装。" IDRETRY recheck_main
silent_abort_main:
  Abort
main_ok:
FunctionEnd

Function un.onInit
recheck_un:
  nsExec::ExecToStack 'tasklist /FI "IMAGENAME eq ${APP_EXE}" /NH'
  Pop $0
  Pop $1
  StrCmp $1 "*${APP_EXE}*" un_running un_ok
un_running:
  IfSilent silent_abort_un
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "${APP_NAME} 正在运行，无法卸载。$\r$\n$\r$\n请先退出程序（含托盘中的图标），再点「重试」。" IDRETRY recheck_un
silent_abort_un:
  Abort
un_ok:
FunctionEnd

; ── 「关于」页：开源协议 / 第三方组件 / 使用协议 ──────────────────────────
Var AboutDialog
Var AboutText
Var AboutBuf

Function AboutPageCreate
  !insertmacro MUI_HEADER_TEXT "关于 / 开源许可" "开源协议、第三方组件与最终用户使用协议"

  nsDialogs::Create 1018
  Pop $AboutDialog
  ${If} $AboutDialog == error
    Abort
  ${EndIf}

  ${NSD_CreateText} 0 0 100% -18u ""
  Pop $AboutText
  SendMessage $AboutText ${EM_SETREADONLY} 1 0

  ; 文案直接写在脚本里：NSIS 字符串上限 1024 字符，这里控制在 700 字以内，
  ; 既不会截断，也不依赖外部文件的编码。
  StrCpy $AboutBuf "${APP_NAME} ${APP_VERSION}$\r$\nCopyright (C) 2026 Lunath$\r$\n$\r$\n【开源协议】$\r$\n本程序以 GNU General Public License v3.0（SPDX：GPL-3.0-only）授权发布。许可全文见安装目录的 LICENSE 与 LICENSES/GPL-3.0.txt。本程序是自由软件，你可以自由使用、研究、修改与再分发；再分发时须保留许可全文与版权声明，并按 GPL-3.0 第 6 条提供完整对应源代码。$\r$\n$\r$\n【第三方组件】$\r$\n下载引擎的部分文件源自 FluxDown 项目（https://github.com/zerx-lab/FluxDown），以 AGPL-3.0-only 授权：downloader.rs、segment_coordinator.rs、segment_advisor.rs、proxy_config.rs、speed_limiter.rs、perf_probe.rs。全文见 LICENSES/AGPL-3.0.txt，逐项清单见 NOTICE。$\r$\n$\r$\n【最终用户使用协议】$\r$\n安装目录 文档/使用协议.txt（共十五条）。协议与 GPL-3.0 全文冲突时，以许可全文为准。$\r$\n$\r$\n【免责声明】$\r$\n本程序按「按原样」提供，不附带任何明示或默示担保；请仅用于合法用途，下载你有权获取的内容。"

  ${NSD_SetText} $AboutText $AboutBuf

  nsDialogs::Show
FunctionEnd

Function AboutPageLeave
  ; 「关于」页只用于展示，没有输入项
FunctionEnd

; ── 组件 ──────────────────────────────────────────────────────────────────
Section "主程序与运行库（必需）" SEC_MAIN
  SectionIn RO
  SetOutPath "$INSTDIR"
  File "/oname=${APP_EXE}" "${BUILD_DIR}\${APP_EXE}"
  File "${BUILD_DIR}\LICENSE"
  File "${BUILD_DIR}\NOTICE"
  File "${BUILD_DIR}\版权与开源许可说明.md"
  SetOutPath "$INSTDIR\文档"
  File "${BUILD_DIR}\README.md"
  File "${BUILD_DIR}\使用协议.txt"
  File "${BUILD_DIR}\更新日志.txt"
  SetOutPath "$INSTDIR\LICENSES"
  File "${BUILD_DIR}\LICENSES\GPL-3.0.txt"
  File "${BUILD_DIR}\LICENSES\AGPL-3.0.txt"
  SetOutPath "$INSTDIR\浏览器扩展"
  File /r "${BUILD_DIR}\浏览器扩展\*"

  ; 卸载器与注册表项
  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "Software\${APP_ID}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName"     "${APP_NAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion"  "${APP_VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher"       "${APP_PUBLISHER}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon"     "$INSTDIR\${APP_EXE}"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" "$0"
SectionEnd

Section "创建桌面快捷方式" SEC_DESKTOP
  CreateShortCut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
SectionEnd

Section /o "创建开始菜单快捷方式" SEC_STARTMENU
  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\使用协议与开源许可.lnk" "$INSTDIR\文档\使用协议.txt"
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk" "$INSTDIR\uninstall.exe"
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_MAIN} "主程序、浏览器扩展、开源许可全文与文档。必装。"
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_DESKTOP} "在桌面放一个快捷方式图标。默认勾选。"
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_STARTMENU} "在开始菜单建立程序、许可说明与卸载入口。默认不勾选。"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; ── 卸载 ──────────────────────────────────────────────────────────────────
Section "Uninstall"
  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\NOTICE"
  Delete "$INSTDIR\版权与开源许可说明.md"
  Delete "$INSTDIR\文档\README.md"
  Delete "$INSTDIR\文档\使用协议.txt"
  Delete "$INSTDIR\文档\更新日志.txt"
  Delete "$INSTDIR\LICENSES\GPL-3.0.txt"
  Delete "$INSTDIR\LICENSES\AGPL-3.0.txt"
  RMDir /r "$INSTDIR\浏览器扩展"
  RMDir "$INSTDIR\文档"
  RMDir "$INSTDIR\LICENSES"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  Delete "$DESKTOP\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\使用协议与开源许可.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"

  ; 开机自启项（设置页写入的）
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${APP_ID}"
  DeleteRegKey HKCU "Software\${APP_ID}"
  DeleteRegKey HKCU "${UNINST_KEY}"

  ; 用户数据默认保留：设置、下载历史是用户的东西，删之前必须问。
  ; 静默卸载不弹窗，一律保留用户数据（宁可不删，不可误删）。
  IfSilent keep_data
  MessageBox MB_YESNO|MB_ICONQUESTION "是否同时删除设置、下载历史与已安装的浏览器扩展副本？$\r$\n$\r$\n选「否」将保留这些数据，重装后仍生效。" IDNO keep_data
    RMDir /r "$APPDATA\${APP_ID}"
    RMDir /r "$LOCALAPPDATA\${APP_ID}"
  keep_data:
SectionEnd
