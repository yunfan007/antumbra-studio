<#
  Penumbra 门禁脚本（PowerShell 7）
  ==================================
  用途：按档位跑验收命令，断言级结果逐条落 .ops\log\gate-<yyyyMMdd>.jsonl。

  档位（预算为参考值，超两倍只记 warn，不翻转结论）：
    quick   3 分钟    cargo check
    core    8 分钟    + cargo test（单测）
    native  20 分钟   + six native smoke（v3 / abi3 / str / async / com / guard）
    ide     25 分钟   + cargo build --bin antumbra，命令总线冒烟（未实现记 skip）
    full    40 分钟   + 示例回归 run_examples.ps1 / 镜像 -Check

  用法：
    pwsh -File dev\tools\ops\gate.ps1 -Stage quick
    pwsh -File dev\tools\ops\gate.ps1 -Stage full -Item W1

  退出码：0 全绿（含 skip）；1 有断言失败；2 运行环境异常（cargo 缺失等）。
  状态字段：pass / fail / skip / warn。skip 与 warn 不计入失败，但都会进报告。
#>
[CmdletBinding()]
param(
    [ValidateSet('quick', 'core', 'native', 'ide', 'full')]
    [string]$Stage = 'quick',
    [string]$Item = '',
    [switch]$NoLog
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$logDir = Join-Path $repo '.ops\log'
$manifestPath = Join-Path $repo '.ops\manifest.json'
if (-not (Test-Path -LiteralPath $logDir)) { New-Item -ItemType Directory -Force -Path $logDir | Out-Null }

$stageOrder = @{ quick = 0; core = 1; native = 2; ide = 3; full = 4 }
$stageIndex = $stageOrder[$Stage]
$budgetSec = @{ quick = 180; core = 480; native = 1200; ide = 1500; full = 2400 }[$Stage]

# 未显式给 -Item 时，从 manifest 取当前 doing 项
if (-not $Item -and (Test-Path -LiteralPath $manifestPath)) {
    try {
        $mf = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
        $doing = @($mf.items | Where-Object { $_.status -eq 'doing' })
        if ($doing.Count -ge 1) { $Item = $doing[0].id }
    } catch {
        Write-Host ("manifest 读取失败（不计为门禁失败）：{0}" -f $_.Exception.Message) -ForegroundColor Yellow
    }
}

$script:Records = [System.Collections.Generic.List[object]]::new()
$script:Failures = [System.Collections.Generic.List[string]]::new()
$script:Total = [Diagnostics.Stopwatch]::StartNew()

function Add-Record {
    param(
        [Parameter(Mandatory)][string]$Assert,
        [Parameter(Mandatory)][string]$Status,   # pass / fail / skip / warn
        [string]$Detail = '',
        [double]$Ms = 0
    )
    $rec = [ordered]@{
        ts         = (Get-Date).ToString('yyyy-MM-ddTHH:mm:ss.fffzzz')
        stage      = $Stage
        item       = $Item
        assert     = $Assert
        status     = $Status
        ok         = ($Status -eq 'pass')
        detail     = $Detail
        elapsed_ms = [math]::Round($Ms, 1)
    }
    $script:Records.Add([pscustomobject]$rec)
    if ($Status -eq 'fail') { $script:Failures.Add(("{0} :: {1}" -f $Assert, $Detail)) }
    $color = switch ($Status) { 'pass' { 'Green' } 'fail' { 'Red' } 'warn' { 'Yellow' } default { 'DarkGray' } }
    Write-Host ("  {0,-4} {1}" -f $Status.ToUpper(), $Assert) -ForegroundColor $color
    if ($Status -in @('fail', 'warn', 'skip') -and $Detail) { Write-Host ("       {0}" -f $Detail) -ForegroundColor DarkGray }
}

function Get-Tail {
    param([string]$Text, [int]$Lines = 15)
    if (-not $Text) { return '' }
    $arr = $Text -split "`r?`n"
    ($arr | Select-Object -Last $Lines) -join ' / '
}

function Invoke-External {
    param(
        [Parameter(Mandatory)][string]$Exe,
        [string[]]$Arguments = @(),
        [string]$WorkDir = $repo
    )
    $old = Get-Location
    try {
        Set-Location -LiteralPath $WorkDir
        $out = & $Exe @Arguments 2>&1 | Out-String
        $code = $LASTEXITCODE
        if ($null -eq $code) { $code = 0 }
    } catch {
        $out = ($_ | Out-String)
        $code = 127
    } finally {
        Set-Location -LiteralPath $old
    }
    return [pscustomobject]@{ ExitCode = $code; Output = $out }
}

Write-Host ("== gate {0}  阶段 {1}  项 {2}  {3} ==" -f $Stage, $Stage, $(if ($Item) { $Item } else { '-' }), (Get-Date -Format 'HH:mm:ss')) -ForegroundColor Cyan

# ---------------------------------------------------------------- quick
$sw = [Diagnostics.Stopwatch]::StartNew()
$r = Invoke-External 'cargo' @('check', '--quiet')
Add-Record 'cargo check 退出码 0（无错误）' $(if ($r.ExitCode -eq 0) { 'pass' } else { 'fail' }) ("exit={0} | {1}" -f $r.ExitCode, (Get-Tail $r.Output 12)) $sw.Elapsed.TotalMilliseconds

if ($stageIndex -lt $stageOrder.core) { }

# ---------------------------------------------------------------- core
if ($stageIndex -ge $stageOrder.core) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $r = Invoke-External 'cargo' @('test', '--quiet')
    $passedMatches = [regex]::Matches($r.Output, 'test result: ok\. (\d+) passed')
    $passed = 0
    foreach ($m in $passedMatches) { $passed += [int]$m.Groups[1].Value }
    $failMatches = [regex]::Matches($r.Output, 'test result: FAILED')
    $status = if ($r.ExitCode -eq 0 -and $passed -ge 1) { 'pass' } else { 'fail' }
    Add-Record ("cargo test 全绿（通过 {0} 个单测）" -f $passed) $status ("exit={0} | 失败组 {1} | {2}" -f $r.ExitCode, $failMatches.Count, (Get-Tail $r.Output 15)) $sw.Elapsed.TotalMilliseconds
    $script:UnitPassed = $passed
}

# ---------------------------------------------------------------- native
$nativeScripts = @(
    @{ Name = 'v3';    Bat = 'build_native_v3.bat' },
    @{ Name = 'abi3';  Bat = 'build_native_abi3.bat' },
    @{ Name = 'str';   Bat = 'build_native_str.bat' },
    @{ Name = 'async'; Bat = 'build_native_async.bat' },
    @{ Name = 'com';   Bat = 'build_native_com.bat' },
    @{ Name = 'guard'; Bat = 'build_native_guard.bat' }
)
if ($stageIndex -ge $stageOrder.native) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $rb = Invoke-External 'cargo' @('build', '--quiet')
    Add-Record 'cargo build 产出 pnb.exe' $(if ($rb.ExitCode -eq 0) { 'pass' } else { 'fail' }) ("exit={0}" -f $rb.ExitCode) $sw.Elapsed.TotalMilliseconds

    $buildDir = Join-Path $repo 'dev\build'
    $script:NativeChecks = 0
    foreach ($n in $nativeScripts) {
        $batPath = Join-Path $buildDir $n.Bat
        if (-not (Test-Path -LiteralPath $batPath)) {
            Add-Record ("原生 {0}（{1}）" -f $n.Name, $n.Bat) 'skip' '脚本不存在' 0
            continue
        }
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $rn = Invoke-External 'cmd' @('/c', $n.Bat) $buildDir
        $ok = ($rn.ExitCode -eq 0) -and ($rn.Output -match 'ALL PASS') -and ($rn.Output -notmatch '^\s*FAIL\s')
        # 静态断言数：本文件里 check(...) 的调用次数，作为该脚本的断言下界
        $cpp = Join-Path $buildDir ("smoke_native_{0}.cpp" -f $n.Name)
        $staticCount = 0
        if (Test-Path -LiteralPath $cpp) {
            $text = Get-Content -LiteralPath $cpp -Raw
            $staticCount = [regex]::Matches($text, '\bcheck\(').Count
            $script:NativeChecks += $staticCount
        }
        Add-Record ("原生 {0} 全绿（check() {1} 条）" -f $n.Name, $staticCount) $(if ($ok) { 'pass' } else { 'fail' }) ("exit={0} | {1}" -f $rn.ExitCode, (Get-Tail $rn.Output 12)) $sw.Elapsed.TotalMilliseconds
    }
}

# ---------------------------------------------------------------- ide
if ($stageIndex -ge $stageOrder.ide) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $ri = Invoke-External 'cargo' @('build', '--quiet', '--bin', 'antumbra')
    Add-Record 'cargo build --bin antumbra' $(if ($ri.ExitCode -eq 0) { 'pass' } else { 'fail' }) ("exit={0} | {1}" -f $ri.ExitCode, (Get-Tail $ri.Output 12)) $sw.Elapsed.TotalMilliseconds
    $ideExe = Join-Path $repo 'target\debug\antumbra.exe'
    Add-Record 'antumbra.exe 存在' $(if (Test-Path -LiteralPath $ideExe) { 'pass' } else { 'fail' }) $ideExe 0

    $bus = Join-Path $repo 'dev\gate\bus_smoke.ps1'
    if (Test-Path -LiteralPath $bus) {
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $rbus = Invoke-External 'pwsh' @('-NoProfile', '-File', $bus) $repo
        Add-Record '命令总线二十行脚本全绿' $(if ($rbus.ExitCode -eq 0) { 'pass' } else { 'fail' }) ("exit={0} | {1}" -f $rbus.ExitCode, (Get-Tail $rbus.Output 12)) $sw.Elapsed.TotalMilliseconds
    } else {
        Add-Record '命令总线二十行脚本全绿' 'skip' '未实现：dev\gate\bus_smoke.ps1 不存在（清单第 5 项）' 0
    }
}

# ---------------------------------------------------------------- full
if ($stageIndex -ge $stageOrder.full) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $rex = Invoke-External 'pwsh' @('-NoProfile', '-File', (Join-Path $repo 'dev\tests\run_examples.ps1')) $repo
    $okCount = [regex]::Matches($rex.Output, '(?m)^\s+ok\s{2,}').Count
    $failCount = [regex]::Matches($rex.Output, '(?m)^\s+FAIL\s').Count
    $status = if ($rex.ExitCode -eq 0 -and $failCount -eq 0) { 'pass' } else { 'fail' }
    Add-Record ("示例回归全绿（ok {0} 条 / FAIL {1} 条）" -f $okCount, $failCount) $status ("exit={0} | {1}" -f $rex.ExitCode, (Get-Tail $rex.Output 15)) $sw.Elapsed.TotalMilliseconds
    $script:ExampleOk = $okCount

    $sw = [Diagnostics.Stopwatch]::StartNew()
    $rd = Invoke-External 'pwsh' @('-NoProfile', '-File', (Join-Path $repo 'dev\tools\docx\dump_spec.ps1'), '-Check') $repo
    Add-Record '镜像与 docx 一致（dump_spec -Check 零差异）' $(if ($rd.ExitCode -eq 0) { 'pass' } else { 'fail' }) ((Get-Tail $rd.Output 4)) $sw.Elapsed.TotalMilliseconds
}

# ---------------------------------------------------------------- 预算
$elapsed = $script:Total.Elapsed.TotalSeconds
if ($elapsed -gt ($budgetSec * 2)) {
    Add-Record ("阶段耗时 {0:N0}s 未超预算两倍（{1}s）" -f $elapsed, ($budgetSec * 2)) 'warn' ("实际 {0:N0}s，预算 {1}s；按口径只重试失败项一次" -f $elapsed, $budgetSec) 0
}
# 中途每步已能捕获异常；这里只兜住脚本级未处理异常
$script:Records | ForEach-Object {
    if ($NoLog) { return }
    ($_ | ConvertTo-Json -Compress -Depth 3) | Add-Content -LiteralPath (Join-Path $logDir ("gate-{0}.jsonl" -f (Get-Date -Format 'yyyyMMdd'))) -Encoding UTF8
}

$pass = @($script:Records | Where-Object { $_.status -eq 'pass' }).Count
$fail = @($script:Records | Where-Object { $_.status -eq 'fail' }).Count
$skip = @($script:Records | Where-Object { $_.status -eq 'skip' }).Count
$warn = @($script:Records | Where-Object { $_.status -eq 'warn' }).Count

Write-Host ''
Write-Host ("汇总：pass {0} / fail {1} / skip {2} / warn {3}，耗时 {4:N0}s（预算 {5}s）" -f $pass, $fail, $skip, $warn, $elapsed, $budgetSec) -ForegroundColor $(if ($fail -eq 0) { 'Green' } else { 'Red' })
if ($script:UnitPassed) { Write-Host ("单测通过 {0}" -f $script:UnitPassed) }
if ($script:NativeChecks) { Write-Host ("原生 check() 静态断言合计 {0}" -f $script:NativeChecks) }
if ($script:ExampleOk) { Write-Host ("示例 ok 断言 {0}" -f $script:ExampleOk) }
if ($fail -gt 0) {
    Write-Host '失败项：' -ForegroundColor Red
    $script:Failures | ForEach-Object { Write-Host ("  - {0}" -f $_) -ForegroundColor Red }
    exit 1
}
exit 0
