# 诊断码目录与实现的一致性门禁。
#
# 两边都要对得上：
#   1. 源码里真实产生的每个码，src/diag_catalog.rs 必须有条目（否则 pnb explain 查不到）；
#   2. 目录里的每个码，源码里必须真的会产生（否则是僵尸条目，误导读者）。
# 只比码，不比文案：文案是给人看的，会随诊断改写而变。
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$src = Join-Path $root "src"
$catalogFile = Join-Path $src "diag_catalog.rs"
$pattern = '"(PN|XL|UM|PB|GF|WB|ST|K)-[A-Z]\d{3}"'

if (-not (Test-Path -LiteralPath $catalogFile)) { throw "找不到 $catalogFile" }

$catalog = @{}
Select-String -LiteralPath $catalogFile -Pattern 'code:\s*"([A-Z]{1,3}-[A-Z]\d{3})"' -AllMatches |
    ForEach-Object { $_.Matches } | ForEach-Object { $catalog[$_.Groups[1].Value] = $true }

$used = @{}
Get-ChildItem -LiteralPath $src -Recurse -Filter *.rs | Where-Object { $_.FullName -ne $catalogFile } |
    ForEach-Object {
        Select-String -LiteralPath $_.FullName -Pattern $pattern -AllMatches |
            ForEach-Object { $_.Matches } |
            ForEach-Object { $used[$_.Value.Trim('"')] = $true }
    }

$missing = @($used.Keys | Where-Object { -not $catalog.ContainsKey($_) } | Sort-Object)
$zombie = @($catalog.Keys | Where-Object { -not $used.ContainsKey($_) } | Sort-Object)

Write-Output ("源码产生的码 {0} 个，目录登记 {1} 个" -f $used.Count, $catalog.Count)
if ($missing.Count -gt 0) { Write-Output ("缺条目：" + ($missing -join " ")) }
if ($zombie.Count -gt 0) { Write-Output ("僵尸条目：" + ($zombie -join " ")) }
if ($missing.Count -gt 0 -or $zombie.Count -gt 0) { exit 1 }
Write-Output "诊断码目录一致"
exit 0
