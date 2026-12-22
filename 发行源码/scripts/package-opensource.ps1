# Lunath Download Tool 开源打包脚本
# 产出干净的开源文件夹：不含构建产物与依赖目录。
# 用法: powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package-opensource.ps1 [-OutDir 路径]
param(
    [string]$OutDir = ""
)
$ErrorActionPreference = "Stop"
$Src = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
if (-not $OutDir) { $OutDir = Join-Path $env:TEMP ("Lunath_Download_Tool_opensource_" + (Get-Date -Format "yyyyMMdd-HHmmss")) }

Write-Host "源: $Src"
Write-Host "目标: $OutDir"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# 依赖目录与构建产物：复制阶段直接跳过，避免先复制再清理。
$skipNames = @("node_modules","target","dist","dist-demo","build","__pycache__",".cache",".venv","venv",".gradle",".idea",".vs","bin","obj","gen",".git")
$robocopyArgs = @($Src, $OutDir, "/E", "/XD") + $skipNames + @("/XF", "*.exe", "*.msi", "*.msix", "*.zip", "*.log", "/NFL", "/NDL", "/NJH", "/NJS", "/NP");
& robocopy.exe @robocopyArgs | Out-Host
$copyCode = $LASTEXITCODE
if ($copyCode -ge 8) { throw ("robocopy 失败, exit=" + $copyCode) }

# 清理阶段再兜一遍（robocopy 的 /XD 对深层目录可能漏掉）
$clean = @("node_modules","src-tauri/target","src-tauri/gen","dist","dist-demo")
foreach ($p in $clean) {
    $full = if ($p -eq 'node_modules') {
        Join-Path $OutDir $p
    } else {
        Join-Path $OutDir "发行源码/$p"
    }
    if (Test-Path $full) { Remove-Item -LiteralPath $full -Recurse -Force }
}

# 源码目录里残留的构建产物一律不进开源包
Get-ChildItem $OutDir -Recurse -File -Force -ErrorAction SilentlyContinue |
    Where-Object { $_.Extension -in @(".exe", ".msi", ".msix") } |
    ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force }

# 校验：开源目录内不得出现依赖目录与构建产物
$leak = Get-ChildItem $OutDir -Recurse -Directory -Force -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -in @("node_modules", "target", "dist", "dist-demo") }
if ($leak) {
    Write-Host "!! 检测到构建产物残留:" -ForegroundColor Red
    $leak | ForEach-Object { Write-Host $_.FullName }
    exit 1
}

# 密钥门禁：命中即 exit 1
& (Join-Path $PSScriptRoot "scan-secrets.ps1") -Path $OutDir
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host ""
Write-Host "开源包已生成: $OutDir" -ForegroundColor Green
$files = Get-ChildItem $OutDir -Recurse -File -Force
$size = ($files | Measure-Object -Property Length -Sum).Sum
Write-Host ("文件数: {0}  总体积: {1:N2} MB" -f $files.Count, ($size / 1MB))
