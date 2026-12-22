#requires -Version 5.1
# 编译自解压安装器，产出交付目录的「Lunath Download Tool v1.2.0 安装程序.exe」+ SHA256。
# 用法: powershell -NoProfile -ExecutionPolicy Bypass -File scripts\build-selfextracting-installer.ps1
param([string]$Root = (Split-Path $PSScriptRoot), [switch]$SkipPayload)
$ErrorActionPreference = 'Stop'
function Get-Sha256Hex([string]$FilePath) {
  $sha = [Security.Cryptography.SHA256]::Create()
  $stream = [IO.File]::OpenRead($FilePath)
  try {
    return (-join ($sha.ComputeHash($stream) | ForEach-Object { $_.ToString('x2') }))
  } finally {
    $stream.Dispose()
    $sha.Dispose()
  }
}
$Src = (Resolve-Path $Root).Path
$ProjectDir = Join-Path $Src 'installer'
$Installer = Join-Path $ProjectDir 'src-tauri'
$Version = (Get-Content (Join-Path $Src 'package.json') -Raw | ConvertFrom-Json).version
$OutDir = Join-Path (Split-Path $Src) '发行版'
if (-not (Test-Path -LiteralPath $OutDir)) { New-Item -ItemType Directory -Path $OutDir -Force | Out-Null }
if (-not $SkipPayload) { & (Join-Path $Src 'scripts\pack-installer-payload.ps1') -Root $Src }
if (-not (Test-Path -LiteralPath (Join-Path $Installer 'payload.zip'))) { throw '缺少 payload.zip' }
# 编译并发显式限定，防内存吃满（AGENTS 并发要求）
$env:CARGO_BUILD_JOBS = '2'
# npm/tauri CLI 从 installer/ 读取 package.json 与 src-tauri/tauri.conf.json；
# 之前误切到 installer/src-tauri（那里没有 package.json），npm run 必然失败。
Push-Location $ProjectDir
try {
  $prev = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
  & npm run tauri:build -- --no-bundle 2>&1 | ForEach-Object { Write-Host $_ }
  $code = $LASTEXITCODE
  $ErrorActionPreference = $prev
} finally { Pop-Location }
if ($code -ne 0) { throw "安装器编译失败 exit=$code" }
$candidates = @($env:CARGO_TARGET_DIR, (Join-Path $Installer 'target'), 'D:\cargo-target-ldt') | Where-Object { $_ }
$built = $candidates | ForEach-Object { Join-Path $_ 'release\lunath-download-tool-installer.exe' } | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if (-not $built) { throw "找不到安装器产物（已找: $($candidates -join '; ')）" }
$actual = (Get-Item -LiteralPath $built).VersionInfo.FileVersion
if ($actual -ne $Version) { throw "安装器版本资源 $actual != $Version" }
$out = Join-Path $OutDir ("Lunath Download Tool v$Version 安装程序.exe")
Copy-Item -LiteralPath $built -Destination $out -Force
$hash = Get-Sha256Hex $out
$size = (Get-Item -LiteralPath $out).Length
# SHA256值.txt 覆盖「发行版」全部成品（格式照抄交付件：文件/SHA256/大小，块间空行；单独重跑本脚本也不会只剩安装器一条）
$sha = Join-Path $OutDir 'SHA256值.txt'
$blocks = Get-ChildItem -LiteralPath $OutDir -File | Where-Object { $_.Name -ne 'SHA256值.txt' } | Sort-Object Name | ForEach-Object {
  $h = Get-Sha256Hex $_.FullName
  "文件: $($_.Name)`nSHA256: $h`n大小: $($_.Length) bytes"
}
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText($sha, (($blocks -join "`n`n") + "`n"), $utf8NoBom)
Write-Host ("[installer] OK: {0} ({1:N2} MB) SHA256={2}" -f $out, ($size / 1MB), $hash) -ForegroundColor Green
