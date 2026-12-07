# 10.2.1（CORONA）的验收：托管/推迟不是终态，环在后续返回边界一定会被回收。
# 三条用例：小环行内回收、大环先推迟再回收、连续多轮不累积。
# 用法：pwsh -NoProfile -File dev\run_gc.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$kc = Join-Path $root 'target\debug\kc.exe'
if (-not (Test-Path $kc)) { throw "先 cargo build（缺 $kc）" }
$work = Join-Path $env:TEMP 'krait_gc'
if (Test-Path $work) { Remove-Item $work -Recurse -Force }
New-Item -ItemType Directory -Path $work | Out-Null

$fail = 0

# 造一个 n 节的环：n0.peer=n1 … n(n-1).peer=n0，然后全部置 null 扔掉唯一入口
function New-Ring([string]$path, [int]$n, [int]$rounds) {
    $sb = [System.Text.StringBuilder]::new()
    [void]$sb.AppendLine('module G.Ring;')
    [void]$sb.AppendLine('')
    [void]$sb.AppendLine('space G.Ring {')
    [void]$sb.AppendLine('    kind N {')
    [void]$sb.AppendLine('        int v = 0;')
    [void]$sb.AppendLine('        N? peer = null;')
    [void]$sb.AppendLine('    }')
    [void]$sb.AppendLine('')
    [void]$sb.AppendLine('    def run() returns void {')
    for ($i = 0; $i -lt $n; $i++) {
        [void]$sb.AppendLine("        N? n$i = new N();")
        [void]$sb.AppendLine("        n$i.v = $i;")
    }
    for ($i = 0; $i -lt $n; $i++) {
        $j = ($i + 1) % $n
        [void]$sb.AppendLine("        n$i.peer = n$j;")
    }
    for ($i = 0; $i -lt $n; $i++) {
        [void]$sb.AppendLine("        n$i = null;")
    }
    [void]$sb.AppendLine('    }')
    [void]$sb.AppendLine('')
    [void]$sb.AppendLine('    def main() returns void {')
    for ($r = 0; $r -lt $rounds; $r++) {
        [void]$sb.AppendLine('        run();')
    }
    [void]$sb.AppendLine('    }')
    [void]$sb.AppendLine('}')
    Set-Content -Path $path -Value $sb.ToString() -Encoding utf8
}

function Case([string]$name, [int]$n, [int]$rounds, [scriptblock]$check) {
    $f = Join-Path $work "ring_${n}_$rounds.krt"
    New-Ring $f $n $rounds
    $o = (& $kc check $f 2>&1) -join "`n"
    if ($LASTEXITCODE -ne 0) { Write-Host "  FAIL $name：编不过`n$o" -ForegroundColor Red; $script:fail++; return }
    $t = (& $kc run $f --gc-trace 2>&1) -join "`n"
    if ($LASTEXITCODE -ne 0) { Write-Host "  FAIL $name：跑不起来`n$t" -ForegroundColor Red; $script:fail++; return }
    $s = (& $kc run $f --gc-stats 2>&1) -join "`n"
    try {
        & $check $t $s
        Write-Host "  ok   $name" -ForegroundColor Green
    } catch {
        Write-Host "  FAIL $name：$_" -ForegroundColor Red
        Write-Host ($t -split "`n" | Select-Object -Last 6)
        $script:fail++
    }
}

Write-Host '== 10.2.1 CORONA 验收 ==' -ForegroundColor Cyan

Case '小环（3 节）：行内裁决直接回收，不推迟' 3 1 {
    param($t, $s)
    if ($t -notmatch 'RECLAIM') { throw '没有任何 RECLAIM' }
    if ($t -match 'ESCROW') { throw '3 节的环不该被推迟' }
    if ($s -notmatch '存活 0') { throw "运行结束时还有存活对象：$($s -split "`n" | Select-Object -Last 1)" }
}

Case '大环（40 节）：预算不够先推迟，后续边界回收干净' 40 1 {
    param($t, $s)
    if ($t -notmatch 'ESCROW') { throw '40 节超过单轮 8 个预算，应该出现推迟' }
    # 断掉 8 个成员的出边之后，Rc 会把剩下的环级联带走，所以第二拍看到的是
    # reaped-dead 而不是又一条 RECLAIM——两条日志都算"推迟之后确实收了"。
    if ($t -notmatch 'RECLAIM|reaped-dead') { throw '推迟之后没有回收' }
    if ($s -notmatch '存活 0') { throw "推迟不是终态，最后必须回收干净：$($s -split "`n" | Select-Object -Last 1)" }
    $peak = [regex]::Match($s, '堆槽 峰值 (\d+)').Groups[1].Value
    if ([int]$peak -lt 40) { throw "峰值不对：$peak" }
}

Case '三轮各 40 节：不累积' 40 3 {
    param($t, $s)
    # 同一个 kind 只有一个分配站点，所以三轮共 120 个对象落在同一个簇里；
    # 断言看的是"收干净"，不是回收次数。
    if ($t -notmatch 'RECLAIM|ESCROW|reaped-dead') { throw '没有任何回收动作' }
    # 峰值不一定是 120：按成员试删除之后，死掉的那半当场就被摘掉了，
    # 所以峰值压在单轮 40 附近才对——峰值要是爬到 120，说明又在整簇等死。
    $peak = [regex]::Match($s, '堆槽 峰值 (\d+)').Groups[1].Value
    if ([int]$peak -lt 40) { throw "峰值偏低，像是没真的分配 3 轮：$peak" }
    if ($s -notmatch '存活 0') { throw "三轮之后还有存活对象：$($s -split "`n" | Select-Object -Last 1)" }
}

# 4. 半死簇：同一个站点上反复造**自环**，第一个留成活口。
#    自环靠 Rc 自己收不掉，只能走试删除；整簇判的话这个活口会把后面几千个孤儿
#    全部钉在账本里（存活与峰值跟着轮数线性涨），按成员判则死的那批逐拍被摘掉。
#    这条判的是"按成员"，不是"按节拍"。
$half = Join-Path $work 'half_dead.krt'
@'
module G.Half;

space G.Half {
    kind N {
        int v = 0;
        N? peer = null;
    }

    def main() returns void {
        N? keep = null;
        int i = 0;
        while i < 6000 {
            N? a = new N();
            a.v = i;
            a.peer = a;
            if i == 0 {
                keep = a;
            }
            i = i + 1;
        }
        assert keep.v == 0, "活口必须还在";
        print("half ok");
    }
}
'@ | Set-Content -Path $half -Encoding utf8
$total++
$t = (& $kc run $half --gc-trace 2>&1) -join "`n"
if ($LASTEXITCODE -ne 0) { Write-Host "  FAIL 半死簇：跑不起来`n$t" -ForegroundColor Red; $script:fail++ }
else {
    $s = (& $kc run $half --gc-stats 2>&1) -join "`n"
    $live = [int][regex]::Match($s, '存活 (\d+)').Groups[1].Value
    $bad = @()
    if ($live -gt 2) { $bad += "收尾还活着 $live 个（只该剩那个活口）" }
    if ($t -notmatch 'partial') { $bad += '没有出现半拆日志 partial' }
    if ($bad.Count -eq 0) { Write-Host "  ok   半死簇（6000 个同一站点自环）：存活 $live、日志有 partial" -ForegroundColor Green }
    else { Write-Host ("  FAIL 半死簇：" + ($bad -join '；')) -ForegroundColor Red; $script:fail++ }
}

# 5. TRYREAP 节拍：清空之后跑一段"不调用任何函数、不返回"的长计算，再重新填满一堆。
#    回收只可能来自指令节拍——要是挂只在返回边界，第二批分配时第一批的账面还在，
#    峰值会是两批之和。这条判的是"按节拍"，不是"按成员"。
$cad = Join-Path $work 'cadence.krt'
@'
module G.Cadence;

space G.Cadence {
    kind N {
        int v = 0;
    }

    def main() returns void {
        list<N> pool = [];
        int i = 0;
        while i < 2000 {
            pool.add(new N());
            i = i + 1;
        }
        int held = pool.count();
        pool.clear();
        // 长计算：这一段里没有任何函数调用与返回，也只能靠指令节拍回收
        int k = 0;
        while k < 300000 {
            k = k + 1;
        }
        list<N> again = [];
        int j = 0;
        while j < 2000 {
            again.add(new N());
            j = j + 1;
        }
        assert held == 2000, "第一阶段真的放了 2000 个";
        print("cadence ok");
    }
}
'@ | Set-Content -Path $cad -Encoding utf8
$total++
$t = (& $kc run $cad 2>&1) -join "`n"
if ($LASTEXITCODE -ne 0) { Write-Host "  FAIL 节拍：跑不起来`n$t" -ForegroundColor Red; $script:fail++ }
else {
    $s = (& $kc run $cad --gc-stats 2>&1) -join "`n"
    $peak = [int][regex]::Match($s, '堆槽 峰值 (\d+)').Groups[1].Value
    if ($peak -le 2600) { Write-Host "  ok   节拍：峰值 $peak（两批各自 2000，说明中途真收了）" -ForegroundColor Green }
    else { Write-Host "  FAIL 节拍：峰值 $peak，第一批到第二批之间根本没复判" -ForegroundColor Red; $script:fail++ }
}

if ($fail -eq 0) {
    Write-Host "`nCORONA 验收通过（5 条）" -ForegroundColor Green
    exit 0
}
Write-Host "`n失败 $fail 条" -ForegroundColor Red
exit 1
