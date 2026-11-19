#requires -Version 5.1
# 生成自解压安装器的内嵌载荷 payload.zip，并落一份 payload.sha256 供安装器内嵌校验（⑬）。
# 用法: powershell -NoProfile -ExecutionPolicy Bypass -File scripts\pack-installer-payload.ps1
# 参考 Lunath Box v13 installer\pack-payload.ps1：版本断言 + 载荷自检。
param([string]$Root = (Split-Path $PSScriptRoot))
$ErrorActionPreference = 'Stop'
$Src = (Resolve-Path $Root).Path
$pkg = Get-Content (Join-Path $Src 'package.json') -Raw | ConvertFrom-Json
$Version = $pkg.version
$cargo = (Select-String -Path (Join-Path $Src 'src-tauri\Cargo.toml') -Pattern '^version\s*=\s*"(.+)"').Matches[0].Groups[1].Value
if ($Version -ne $cargo) { throw "版本不一致 package.json=$Version Cargo.toml=$cargo；先跑 node scripts\sync-version.mjs" }
$candidates = @($env:CARGO_TARGET_DIR, (Join-Path $Src 'src-tauri\target'), 'D:\cargo-target-ldt') | Where-Object { $_ }
$mainExe = $candidates | ForEach-Object { Join-Path $_ 'release\lunath-download-tool.exe' } | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if (-not $mainExe) { throw "主程序不存在（已找: $($candidates -join '; ')）；先构建主程序 release，或设置 CARGO_TARGET_DIR" }
$mainVer = (Get-Item -LiteralPath $mainExe).VersionInfo.FileVersion
if ($mainVer -ne $Version) { throw "主程序版本不对: $mainVer，应为 $Version" }

$Temp = Join-Path $env:TEMP ('ldt-payload-' + [guid]::NewGuid().ToString('N'))
$payloadZip = Join-Path $Src 'installer\src-tauri\payload.zip'
New-Item -ItemType Directory -Path $Temp -Force | Out-Null
Copy-Item -LiteralPath $mainExe -Destination (Join-Path $Temp 'Lunath Download Tool.exe') -Force
$mainHash = (Get-FileHash -LiteralPath $mainExe -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -LiteralPath (Join-Path $Temp 'payload.sha256') -Value ("$mainHash  Lunath Download Tool.exe") -Encoding ASCII

# 许可与文档（若存在则随包安装，路径与旧 NSIS 包保持一致）
$extras = @(
  @{ s = (Join-Path (Split-Path $Src) '文档\协议\使用协议_v1.1.0.md'); d = '使用协议.md' },
  @{ s = (Join-Path (Split-Path $Src) '文档\协议\NOTICE.md'); d = 'NOTICE.md' },
  @{ s = (Join-Path (Split-Path $Src) '文档\协议\LICENSE.md'); d = 'LICENSE.md' }
)
foreach ($e in $extras) { if (Test-Path -LiteralPath $e.s) { Copy-Item -LiteralPath $e.s -Destination (Join-Path $Temp $e.d) -Force } }

Add-Type -AssemblyName System.IO.Compression.FileSystem
if (Test-Path -LiteralPath $payloadZip) { Remove-Item -LiteralPath $payloadZip -Force }
[System.IO.Compression.ZipFile]::CreateFromDirectory($Temp, $payloadZip, [System.IO.Compression.CompressionLevel]::Optimal, $false)
$zip = [System.IO.Compression.ZipFile]::OpenRead($payloadZip)
$names = @($zip.Entries | ForEach-Object { $_.FullName -replace '/', '\' })
$zip.Dispose()
if ($names -notcontains 'Lunath Download Tool.exe') { throw 'payload.zip 缺少主程序，安装器不可用' }
# ⑬ 自解压安装程序内嵌 payload.sha256：payload.zip 的 SHA-256（sha256sum 单行格式）。
# 安装器把它 include_str! 编译进 exe，安装时先校验载荷完整性再解压，改一个字节即拒装。
$zipHash = (Get-FileHash -LiteralPath $payloadZip -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -LiteralPath (Join-Path $Src 'installer\src-tauri\payload.sha256') -Value ("$zipHash  payload.zip") -Encoding ASCII
Remove-Item -LiteralPath $Temp -Recurse -Force
$size = (Get-Item -LiteralPath $payloadZip).Length
Write-Host ("[payload] OK: {0} -> payload.zip ({1:N2} MB)" -f $Version, ($size / 1MB)) -ForegroundColor Green
