#requires -Version 5.1
# 用当前用户证书存储中的受信任代码签名证书签名 EXE。
# 不读取 PFX/密码文件；证书指纹只从环境变量传入。
param(
  [Parameter(Mandatory = $true)][string]$OutDir,
  [Parameter(Mandatory = $true)][string]$Version
)
$ErrorActionPreference = 'Stop'

$thumb = ($env:LDT_SIGN_CERT_THUMBPRINT -replace '\s', '').ToUpperInvariant()
if ($thumb -notmatch '^[0-9A-F]{40,64}$') {
  throw 'LDT_SIGN_CERT_THUMBPRINT 未设置或格式不正确'
}

$signtool = $null
$cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue | Select-Object -First 1
if ($cmd) {
  $signtool = $cmd.Source
} else {
  $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
  if (Test-Path -LiteralPath $kits) {
    $signtool = Get-ChildItem -LiteralPath $kits -Directory |
      Sort-Object Name -Descending |
      ForEach-Object { Join-Path $_.FullName 'x64\signtool.exe' } |
      Where-Object { Test-Path -LiteralPath $_ } |
      Select-Object -First 1
  }
}
if (-not $signtool) {
  throw '找不到 signtool.exe；请安装 Windows SDK Signing Tools'
}

$timestamp = if ($env:LDT_TIMESTAMP_URL) { $env:LDT_TIMESTAMP_URL } else { 'https://timestamp.digicert.com' }
$targets = @(
  (Join-Path $OutDir "Lunath Download Tool v$Version 安装程序.exe"),
  (Join-Path $OutDir "Lunath Download Tool v$Version 绿色版.exe")
)

foreach ($file in $targets) {
  if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "待签名文件不存在: $file" }
  & $signtool sign /sha1 $thumb /fd SHA256 /tr $timestamp /td SHA256 $file
  if ($LASTEXITCODE -ne 0) { throw "签名失败: $file exit=$LASTEXITCODE" }
  $sig = Get-AuthenticodeSignature -LiteralPath $file
  if ($sig.Status -ne 'Valid') { throw "签名验证失败: $file status=$($sig.Status)" }
  Write-Host "[sign] OK: $file"
}
