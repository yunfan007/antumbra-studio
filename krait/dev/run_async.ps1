# 9.7 / 20.3：M5 异步侧的验收入口。
# 跑 dev\async 下所有 *.test.krt 的 @test，并要求六个用例名一个不少（防止"删测试"式通过）。
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$kc = Join-Path $root 'target\debug\kc.exe'
if (-not (Test-Path $kc)) {
    Write-Host '先 cargo build'
    exit 2
}

$want = @(
    'a97_cancel_finally_first',
    'a97_await_error_not_swallowed',
    'a97_parent_fail_cancels_children',
    'a97_timeout_closes_block',
    'a97_hundred_aggregation',
    'a97_nested_group_inner_first'
)

$out = & $kc test dev\async 2>&1 | Out-String
$code = $LASTEXITCODE
Write-Host $out.TrimEnd()

$missing = @()
foreach ($n in $want) {
    if ($out -notmatch ('\[ok\]\s+' + [regex]::Escape($n))) {
        $missing += $n
    }
}
if ($missing.Count -gt 0) {
    Write-Host ("9.7 缺少通过的用例：" + ($missing -join ', '))
    exit 1
}
if ($code -ne 0) { exit $code }

# 9.5：线程池。同一份程序单线程与两线程结果必须一致，且两线程要真的更快。
$o1 = (& $kc run dev\pool\pool_async.krt) -join "`n"
$c1 = $LASTEXITCODE
$o2 = (& $kc run dev\pool\pool_async.krt --async-threads 2) -join "`n"
$c2 = $LASTEXITCODE
if ($c1 -ne 0 -or $c2 -ne 0) { Write-Host "线程池运行失败：single=$c1 pool=$c2`n$o1`n$o2"; exit 1 }
if ($o1.Trim() -ne $o2.Trim()) { Write-Host "单线程与线程池结果不一致：[$o1] vs [$o2]"; exit 1 }
if ($o1 -notmatch '^809999100000$') { Write-Host "线程池用例结果不对：$o1"; exit 1 }
$t1 = (Measure-Command { & $kc run dev\pool\pool_async.krt | Out-Null }).TotalMilliseconds
$t2 = (Measure-Command { & $kc run dev\pool\pool_async.krt --async-threads 2 | Out-Null }).TotalMilliseconds
if ($t2 -ge $t1 * 0.85) {
    Write-Host ("两线程没有跑出并行：single={0:N0}ms pool={1:N0}ms" -f $t1, $t2)
    exit 1
}
Write-Host ("9.5 线程池：single={0:N0}ms pool={1:N0}ms，输出一致" -f $t1, $t2)

# 线程池里的取消：必须很快返回，不能在等 worker 上挂住
$pc = (& $kc run dev\pool\pool_cancel.krt --async-threads 2) -join "`n"
if ($LASTEXITCODE -ne 0 -or $pc.Trim() -ne 'cancelled') {
    Write-Host "线程池取消用例不对：$pc"
    exit 1
}

# K-A010：有全局的程序开线程池必须明确拒绝，不能静默降级
$g1 = (& $kc run dev\pool\pool_globals.krt) -join "`n"
if ($LASTEXITCODE -ne 0 -or $g1.Trim() -ne '2') { Write-Host "全局程序单线程结果不对：$g1"; exit 1 }
$g2 = (& $kc run dev\pool\pool_globals.krt --async-threads 2 2>&1) -join "`n"
if ($LASTEXITCODE -ne 1) { Write-Host "全局 + 线程池应该退出 1：$g2"; exit 1 }
if ($g2 -notmatch 'K-A010') { Write-Host "全局 + 线程池没报 K-A010：$g2"; exit 1 }

Write-Host '异步验收通过（9.7 六个用例全绿 + 9.5 线程池）'
exit 0
