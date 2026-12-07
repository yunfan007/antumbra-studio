# M0 验收脚本：dev\spec\neg 下每个负例必须报出文件名里那个码（13.2、附录 D 第二条）。
# 用法：pwsh -NoProfile -File dev\run_spec.ps1
$ErrorActionPreference = 'Stop'
$kc = Join-Path $PSScriptRoot '..\target\debug\kc.exe'
if (-not (Test-Path $kc)) {
    Write-Host "先 cargo build：找不到 $kc"
    exit 2
}
$fail = 0
$total = 0

function Run-One([string]$path, [string]$expectCode, [string]$expectKind) {
    $script:total++
    $out = & $kc check $path 2>&1 | Out-String
    $code = $LASTEXITCODE
    $name = Split-Path $path -Leaf
    $hasCode = $out -match [regex]::Escape($expectCode)
    $wantExit = if ($expectKind -eq 'warn') { 0 } else { 1 }
    $ok = $hasCode -and ($code -eq $wantExit)
    if ($ok) {
        Write-Host ("  ok   {0} -> {1}" -f $name, $expectCode)
    } else {
        $script:fail++
        Write-Host ("  FAIL {0} 期望 {1}（退出 {2}），实际退出 {3}" -f $name, $expectCode, $wantExit, $code)
        Write-Host ($out -split "`n" | Select-Object -First 8 | Out-String)
    }
}

Write-Host "== 负例：每条的码号都要对上 =="
$seen = @{}
Get-ChildItem (Join-Path $PSScriptRoot 'spec\neg\*.krt') | Sort-Object Name | ForEach-Object {
    $n = $_.BaseName
    if ($n -eq 'multi_errors') { return }
    # k_s010_colon -> K-S010
    if ($n -match '^k_([stmfa])([0-9]{3})') {
        $code = 'K-' + $matches[1].ToUpper() + $matches[2]
        $kind = if ($n -match 'k_s041' -or $n -match 'k_s081' -or $n -match 'k_m010' -or $n -match 'k_t100' -or $n -match 'k_a021' -or $n -match 'k_t094') { 'warn' } else { 'error' }
        $seen[$code] = $true
        Run-One $_.FullName $code $kind
    } else {
        Write-Host ("  skip {0}：文件名里没有码号" -f $n)
    }
}

Write-Host "== 错误恢复：一个文件至少报 3 个错误（13.4） =="
$total++
$out = & $kc check (Join-Path $PSScriptRoot 'spec\neg\multi_errors.krt') 2>&1 | Out-String
$errs = ([regex]::Matches($out, '错误 K-')).Count
if ($errs -ge 3) {
    Write-Host ("  ok   multi_errors 报出 {0} 个错误" -f $errs)
} else {
    $fail++
    Write-Host ("  FAIL multi_errors 只报出 {0} 个错误" -f $errs)
    Write-Host $out
}

Write-Host "== 正例：两种块模式各一条 =="
$total++
Get-ChildItem (Join-Path $PSScriptRoot 'spec\pos\*.krt') | Sort-Object Name | ForEach-Object {
    $out = & $kc check $_.FullName 2>&1 | Out-String
    if ($LASTEXITCODE -eq 0) {
        Write-Host ("  ok   {0}" -f $_.Name)
    } else {
        $script:fail++
        Write-Host ("  FAIL {0}" -f $_.Name)
        Write-Host $out
    }
}

Write-Host "== 规范第 18 章示例必须编得过（M0 只到语法） =="
$total++
$ch18 = Join-Path $PSScriptRoot 'examples\ch18_baily.krt'
$out = & $kc check $ch18 2>&1 | Out-String
if ($LASTEXITCODE -eq 0) {
    Write-Host "  ok   ch18_baily.krt"
} else {
    $fail++
    Write-Host "  FAIL ch18_baily.krt"
    Write-Host $out
}

Write-Host "== spec\run 下的可执行用例（kc run 必须零错误退出） =="
Push-Location (Split-Path $PSScriptRoot -Parent)
Get-ChildItem (Join-Path $PSScriptRoot 'spec\run\*.krt') | Sort-Object Name | ForEach-Object {
    $total++
    $out = & $kc run $_.FullName 2>&1 | Out-String
    if ($LASTEXITCODE -eq 0) {
        Write-Host ("  ok   {0}" -f $_.Name)
    } else {
        $fail++
        Write-Host ("  FAIL {0}" -f $_.Name)
        Write-Host $out
    }
}
Pop-Location

Write-Host ""
if ($fail -eq 0) {
    Write-Host ("全部通过（{0} 项）" -f $total)
} else {
    Write-Host ("失败 {0} / {1} 项" -f $fail, $total)
    exit 1
}
