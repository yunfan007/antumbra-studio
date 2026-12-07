# CORONA 回归：托管簇的试删除复判必须在运行期发生，不能攒到进程退出。
# 三个用例：
#   1. 小环（3 节）走内联裁决，直接 drop，不进托管；
#   2. 大环（40 节 = 80 对象）超过内联上界，先托管，下一轮 CORONA 整簇回收；
#   3. 大环连做三轮：每轮的托管都在下一轮开始前被回收，存活对象数不累加。
$ErrorActionPreference = "Stop"
$pnb = Join-Path $PSScriptRoot "..\..\target\debug\pnb.exe"
if (-not (Test-Path -LiteralPath $pnb)) {
    throw "找不到 $pnb，请先运行 cargo build --bin pnb"
}

$tmp = Join-Path $env:TEMP ("pnb_corona_" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tmp | Out-Null

function New-Ring([int]$n, [int]$rounds) {
    $sb = [System.Text.StringBuilder]::new()
    [void]$sb.AppendLine("namespace corona.test;")
    [void]$sb.AppendLine("using System.Console as con;")
    [void]$sb.AppendLine("[local] struct Ring { kids: List<Ring>, }")
    [void]$sb.AppendLine("void Tick() { }")
    [void]$sb.AppendLine("void Build() {")
    for ($i = 0; $i -lt $n; $i++) { [void]$sb.AppendLine("    let n$i`: Ring = Ring { kids: List::New() };") }
    for ($i = 0; $i -lt $n; $i++) { [void]$sb.AppendLine("    n$i.kids.Add(n$(($i + 1) % $n));") }
    [void]$sb.AppendLine("}")
    [void]$sb.AppendLine("Result<(), WinError> Main() {")
    for ($r = 1; $r -le $rounds; $r++) {
        [void]$sb.AppendLine("    Build();")
        [void]$sb.AppendLine("    Tick();")
    }
    [void]$sb.AppendLine("    return Ok(());")
    [void]$sb.AppendLine("}")
    $sb.ToString()
}

# 4. 半死簇：同一个弱连通块里，一半成环后失去全部活入口，另一半还被 head 锚住。
#    整簇判的话 live_in 永远不归零，死的那半会永远挂在托管区；按成员试删只摘死的那半。
function New-HalfDead([int]$dead, [int]$liveN, [int]$rounds) {
    $sb = [System.Text.StringBuilder]::new()
    [void]$sb.AppendLine("namespace corona.test;")
    [void]$sb.AppendLine("using System.Console as con;")
    [void]$sb.AppendLine("[local] struct Ring { kids: List<Ring>, }")
    [void]$sb.AppendLine("void Tick() { }")
    [void]$sb.AppendLine("Ring Build() {")
    for ($i = 0; $i -lt $dead; $i++) { [void]$sb.AppendLine("    let d$i`: Ring = Ring { kids: List::New() };") }
    for ($i = 0; $i -lt $liveN; $i++) { [void]$sb.AppendLine("    let k$i`: Ring = Ring { kids: List::New() };") }
    # 死的那圈：d0 -> d1 -> ... -> d(last) -> d0
    for ($i = 0; $i -lt $dead; $i++) {
        $j = ($i + 1) % $dead
        [void]$sb.AppendLine("    d$i.kids.Add(d$j);")
    }
    # 活得那圈：k0 -> ... -> k(last)，由返回值锚住 k0
    for ($i = 0; $i -lt $liveN; $i++) {
        $j = ($i + 1) % $liveN
        [void]$sb.AppendLine("    k$i.kids.Add(k$j);")
    }
    # 一条从死圈指向活圈的边：两者并进同一个弱连通块（同一个簇），
    # 但活圈仍然只能从 head 到达，死圈从任何活对象都到不了。
    [void]$sb.AppendLine("    d0.kids.Add(k0);")
    [void]$sb.AppendLine("    return k0;")
    [void]$sb.AppendLine("}")
    [void]$sb.AppendLine("Result<(), WinError> Main() {")
    [void]$sb.AppendLine("    let head: Ring = Build();")
    for ($r = 1; $r -le $rounds; $r++) {
        [void]$sb.AppendLine("    Tick();")
    }
    [void]$sb.AppendLine("    return Ok(());")
    [void]$sb.AppendLine("}")
    $sb.ToString()
}

function Run-Case([string]$name, [string]$source, [hashtable]$expect) {
    $file = Join-Path $tmp "$name.pnb"
    Set-Content -LiteralPath $file -Value $source -Encoding UTF8
    # CORONA/VERDICT 的裁决日志只在 --stats 下打，回收行为本身是语言事实，所以这里显式要它。
    $out = & $pnb run $file --stats 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) { throw "$name 运行失败：`n$out" }
    foreach ($k in $expect.Keys) {
        $m = [regex]::Matches($out, [regex]::Escape($k))
        if ($m.Count -ne $expect[$k]) {
            throw "$name 期望 `"$k`" 出现 $($expect[$k]) 次，实际 $($m.Count) 次：`n$out"
        }
    }
    Write-Output "ok   $name"
    Write-Output ($out -split "`n" | Where-Object { $_ -match "CORONA|堆槽|结果" } | ForEach-Object { "     " + $_.Trim() })
}

# 1. 小环：内联裁决，不托管
Run-Case "small_ring_inline" (New-Ring 3 1) @{
    "VERDICT escrow" = 0
    "CORONA reclaim" = 0
    "结果 Ok(())"    = 1
}

# 2. 大环：先托管，下一轮 CORONA 回收
Run-Case "big_ring_escrow_then_reclaim" (New-Ring 40 1) @{
    "reason=big-cluster" = 1
    "CORONA reclaim"     = 1
    "结果 Ok(())"        = 1
}

# 3. 三轮：每轮都被回收，存活对象数不随轮数增长
Run-Case "three_rounds_no_accumulation" (New-Ring 40 3) @{
    "CORONA reclaim" = 3
    "结果 Ok(())"    = 1
}

# 4. 半死簇：一个簇里死圈 40 对象、活圈 40 对象。
#    整簇判的话 live_in 永远不归零，死的那半会永远挂在托管区；
#    按成员试删只摘死的那半（partial left=40），活的那半留到它自己的持有者消失。
Run-Case "half_dead_cluster_partial" (New-HalfDead 20 20 6) @{
    "partial left=40" = 1
    # 根集完整后，根任务的 Result 值仍被任务表持有到进程退出（它就是这个程序的结果），
    # 所以退出时恰有 1 个对象存活；修复前它会被提前拆掉，那是释放后使用。
    "存活 1"          = 1
    "结果 Ok(())"     = 1
}

Remove-Item -LiteralPath $tmp -Recurse -Force
Write-Output "CORONA 回归全部通过"
