@echo off
chcp 65001 >nul
setlocal
title ?? Lunath Download Tool ?????
echo.
echo   ============================================
echo     Lunath Download Tool ???????
echo   ============================================
echo.
echo   ??????: %LOCALAPPDATA%\LunathDownloadTool\Extension
echo.

powershell -NoProfile -ExecutionPolicy Bypass -Command "$ErrorActionPreference='Stop'; $src=Join-Path '%~dp0' '..'; $src=(Resolve-Path $src).Path; $dst=Join-Path $env:LOCALAPPDATA 'LunathDownloadTool\Extension'; if(Test-Path $dst){Remove-Item $dst -Recurse -Force}; New-Item -ItemType Directory -Path $dst -Force | Out-Null; Copy-Item (Join-Path $src 'background.js') $dst -Force; Copy-Item (Join-Path $src 'manifest.json') $dst -Force; Copy-Item (Join-Path $src 'popup.html') $dst -Force; Copy-Item (Join-Path $src 'popup.js') $dst -Force; Copy-Item (Join-Path $src 'options.html') $dst -Force; Copy-Item (Join-Path $src 'options.js') $dst -Force; if(-not (Test-Path (Join-Path $dst 'manifest.json'))){Write-Host '????'; exit 1}; Write-Host ('????: ' + $dst); $edge='C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe'; if(-not (Test-Path $edge)){$edge='C:\Program Files\Microsoft\Edge\Application\msedge.exe'}; if(Test-Path $edge){Start-Process $edge 'edge://extensions'} else { $chrome='C:\Program Files\Google\Chrome\Application\chrome.exe'; if(Test-Path $chrome){Start-Process $chrome 'chrome://extensions'} else {Write-Host '??? Edge/Chrome?????????????'} }"
if errorlevel 1 (
  echo.
  echo   ???????????????
  pause
  exit /b 1
)
echo.
echo   ????????????????????????
echo   ??????????????????????
echo.
pause
endlocal
