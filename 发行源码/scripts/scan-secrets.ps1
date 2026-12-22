param(
    [Parameter(Mandatory = $true)][string]$Path,
    [switch]$ShowAll,
    [int]$MaxFileSizeKB = 2048
)

# 开源交付密钥门禁: 扫描目录里的明文凭据, 命中即 exit 1。
# 可单独对整个源码树跑:
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\scan-secrets.ps1 -Path src-tauri\src
# 规则覆盖: 私钥块 / token 前缀 / ssh 连接串 / password 赋值 / secret 赋值 / 高熵串。
# 白名单见 scripts\secret-scan-allowlist.txt (只放协议公开常量与测试假样本, 每条写明理由)。
$ErrorActionPreference = 'Continue'

$rules = [ordered]@{
    'private-key'     = '-----BEGIN [A-Z ]*PRIVATE KEY-----'
    'token-prefix'    = '(?:(?:ghp_|gho_|ghs_|ghr_)[A-Za-z0-9]{20,}|glpat-[A-Za-z0-9_\-]{20,}|sk-[A-Za-z0-9]{16,}|xox[baprs]-[A-Za-z0-9\-]{10,}|AKIA[0-9A-Z]{12,})'
    'ssh-connection'  = '(?i)(?:ssh\s+-i\s+\S+|ssh\s+[A-Za-z0-9_.\-]+@\S+|root@\d{1,3}(?:\.\d{1,3}){3})'
    'password-assign' = '(?i)(?:password|passwd|pwd)\s*[:=]\s*["''][^"''\s]{6,}["'']'
    'secret-assign'   = '(?i)(?:client[_-]?secret|app[_-]?secret|api[_-]?key|secret[_-]?key|access[_-]?token|refresh[_-]?token|auth[_-]?token)\s*[:=]\s*["''][^"''\s]{8,}["'']'
    'hex-secret'      = '(?i)(?:client[_-]?id|client[_-]?secret|token|secret|api[_-]?key)[^=]{0,24}[=:]\s*["''][0-9a-f]{24,}["'']'
    'entropy-hex32'   = '[:=]\s*["''][0-9a-fA-F]{32,}["'']'
    'entropy-b64-40'  = '[:=]\s*["''][A-Za-z0-9+/]{40,}={0,2}["'']'
}

# 免扫描的已知噪声: 锁文件里的 integrity 哈希、sourcemap、压缩产物目录
$skipFileNames = @('package-lock.json', 'Cargo.lock', 'bun.lockb', 'bun.lock', 'pnpm-lock.yaml', 'yarn.lock', 'npm-shrinkwrap.json')
$skipDirNames = @('node_modules', 'target', 'dist', 'dist-demo', 'build', 'gen', '__pycache__', '.cache', '.venv', 'venv', '.gradle', '.idea', '.vs', 'bin', 'obj', '.git')
$exts = @('.rs', '.ts', '.tsx', '.js', '.jsx', '.mjs', '.cjs', '.json', '.ps1', '.psm1', '.toml', '.yml', '.yaml', '.env', '.md', '.txt', '.config', '.ini', '.sh', '.bat', '.cmd', '.html', '.css', '.py', '.java', '.cs', '.go', '.sql', '.xml', '.properties', '.conf')
$bareNames = @('.env', '.npmrc', '.gitignore', '.gitattributes', 'Dockerfile', 'Makefile')

# ── 读白名单 ──
$allow = @()
$allowFile = Join-Path $PSScriptRoot 'secret-scan-allowlist.txt'
if (Test-Path $allowFile) {
    foreach ($line in Get-Content $allowFile -Encoding UTF8) {
        $t = $line.Trim()
        if (-not $t -or $t.StartsWith('#')) { continue }
        $parts = $t.Split('|')
        if ($parts.Count -lt 3) { continue }
        $allow += [pscustomobject]@{
            Path = $parts[0]
            Rule = $parts[1]
            Why  = $parts[2]
        }
    }
}

function Is-SkipPath([string]$rel) {
    $segs = $rel -split '[\\/]'
    foreach ($s in $segs) {
        if ($skipDirNames -contains $s) { return $true }
    }
    $leaf = $segs[-1]
    if ($skipFileNames -contains $leaf) { return $true }
    if ($bareNames -contains $leaf) { return $true }
    return $false
}

Write-Host "[scan] scanning: $Path"
$real = @()
$ignored = @()
$scanned = 0

$files = Get-ChildItem -LiteralPath $Path -Recurse -File -Force -ErrorAction SilentlyContinue
foreach ($f in $files) {
    $rel = $f.FullName.Substring((Resolve-Path -LiteralPath $Path).Path.Length).TrimStart('\', '/')
    if (Is-SkipPath $rel) { continue }
    $ext = $f.Extension.ToLower()
    if ($ext -and ($exts -notcontains $ext)) { continue }
    if (-not $ext -and ($bareNames -notcontains $f.Name)) { continue }
    if ($f.Length -gt ($MaxFileSizeKB * 1024)) { continue }

    $lines = Get-Content -LiteralPath $f.FullName -Encoding UTF8 -ErrorAction SilentlyContinue
    if (-not $lines) { continue }
    $scanned++

    for ($i = 0; $i -lt $lines.Count; $i++) {
        foreach ($ruleName in $rules.Keys) {
            $m = [regex]::Match($lines[$i], $rules[$ruleName])
            if (-not $m.Success) { continue }
            $hit = [pscustomobject]@{
                Rel  = ($rel -replace '\\', '/')
                Line = $i + 1
                Rule = $ruleName
            }
            $ok = $false
            # 发行清单/官网回退数据里的公开 SHA-256 是完整性校验值，不是凭据。
            if ($ruleName -like 'entropy-*' -and $lines[$i] -match '(?i)\b(?:sha-?(?:1|256|384|512)|md5)\b') {
                $ok = $true
            }
            foreach ($a in $allow) {
                if ($a.Rule -ne '*' -and $a.Rule -ne $ruleName) { continue }
                if ($hit.Rel -like ('*' + ($a.Path -replace '\\', '/') + '*')) { $ok = $true; break }
            }
            if ($ok) { $ignored += $hit } else { $real += $hit }
        }
    }
}

Write-Host ("[scan] scanned files: {0}" -f $scanned)

if ($ignored.Count -gt 0) {
    Write-Host ("[scan] allowlisted hits: {0}" -f $ignored.Count)
    if ($ShowAll) { $ignored | ForEach-Object { Write-Host ("  [ALLOW] {0}:{1} ({2})" -f $_.Rel, $_.Line, $_.Rule) } }
}

if ($real.Count -gt 0) {
    Write-Host ("[scan] POTENTIAL SECRETS: {0}" -f $real.Count) -ForegroundColor Red
    # 不输出命中行原文：未来若误提交真实凭据，CI 日志不能成为二次泄露渠道。
    $real | Select-Object -First 50 | ForEach-Object { Write-Host ("  {0}:{1} [{2}]" -f $_.Rel, $_.Line, $_.Rule) }
    if ($real.Count -gt 50) { Write-Host ("  ... plus {0} more" -f ($real.Count - 50)) }
    exit 1
}

Write-Host "[scan] clean: no unallowlisted credential patterns found" -ForegroundColor Green
exit 0
