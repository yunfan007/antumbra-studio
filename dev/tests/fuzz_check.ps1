# 变异测试：拿真实示例做种子，按固定规则改坏，检查 pnb check 是否稳（不 panic、不挂死、退出码可解释）。
# 用法：pwsh -File dev\tests\fuzz_check.ps1 [-Cases 300] [-TimeoutSec 10]
param(
    [int]$Cases = 300,
    [int]$TimeoutSec = 10,
    [string]$Pnb = '',
    [string]$Work = '',
    [ValidateSet('check', 'build', 'run')]
    [string]$Cmd = 'check'
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
if (-not $Pnb) { $Pnb = Join-Path $repo 'target\release\pnb.exe' }
if (-not (Test-Path -LiteralPath $Pnb)) { throw "找不到 pnb：$Pnb" }
if (-not $Work) { $Work = Join-Path $env:TEMP 'pnb-fuzz' }
if (Test-Path -LiteralPath $Work) { Remove-Item -LiteralPath $Work -Recurse -Force }
New-Item -ItemType Directory -Path $Work -Force | Out-Null

$seedRoots = @((Join-Path $repo 'examples'), (Join-Path $repo 'dev\examples')) | Where-Object { Test-Path -LiteralPath $_ }
$seeds = $seedRoots | ForEach-Object { Get-ChildItem $_ -Recurse -Filter *.pnb } | Sort-Object FullName
if ($seeds.Count -eq 0) { throw '没有种子文件' }

# 固定种子，结果可复现
$rng = [System.Random]::new(20261207)
$alphabet = @('{', '}', '(', ')', '<', '>', ';', ':', '=', '+', '"', '`', '$', '\', 'fn', 'let', 'move', 'null', '0', '99999999999999999999', "`n")

function Mutate([string]$text, [int]$mode) {
    $n = $text.Length
    if ($n -lt 4) { return $text }
    switch ($mode) {
        0 { return $text.Substring(0, [Math]::Max(1, $n / 2)) }                       # 截断
        1 { return $text.Substring(0, $rng.Next(1, $n)) }                             # 随机截断
        2 {                                                                           # 删一段
            $i = $rng.Next(0, $n - 2); $len = [Math]::Min($rng.Next(1, 40), $n - $i)
            return $text.Remove($i, $len)
        }
        3 {                                                                           # 插一段
            $i = $rng.Next(0, $n); return $text.Insert($i, $alphabet[$rng.Next(0, $alphabet.Count)])
        }
        4 {                                                                           # 括号翻转
            $map = @{ '{' = '}'; '}' = '{'; '(' = ')'; ')' = '('; '<' = '>'; '>' = '<'; '[' = ']'; ']' = '[' }
            $chars = $text.ToCharArray()
            for ($k = 0; $k -lt 3; $k++) {
                $j = $rng.Next(0, $chars.Count)
                $c = [string]$chars[$j]
                if ($map.ContainsKey($c)) { $chars[$j] = [char]$map[$c] }
            }
            return -join $chars
        }
        5 {                                                                           # 行洗牌
            $lines = $text -split "`n"
            if ($lines.Count -lt 3) { return $text }
            $a = $rng.Next(0, $lines.Count); $b = $rng.Next(0, $lines.Count)
            $tmp = $lines[$a]; $lines[$a] = $lines[$b]; $lines[$b] = $tmp
            return ($lines -join "`n")
        }
        6 { return $text + $text.Substring(0, [Math]::Min(200, $n)) }                   # 拼接自身
        7 {                                                                           # 深括号
            return ('(' * 5000) + $text
        }
        8 { return ("`n" * 20000) + $text }                                            # 超长空白
        9 { return $text.Replace('fn', 'fn fn fn') }                                   # 关键字堆叠
        default { return $text }
    }
}

$panics = @()
$timeouts = @()
$badExit = @()
for ($i = 0; $i -lt $Cases; $i++) {
    $seed = $seeds[$i % $seeds.Count]
    $text = Get-Content -LiteralPath $seed.FullName -Raw -Encoding UTF8
    $mode = $i % 10
    $mut = Mutate $text $mode
    $file = Join-Path $Work ("case{0:d4}.pnb" -f $i)
    [System.IO.File]::WriteAllText($file, $mut, (New-Object System.Text.UTF8Encoding($false)))

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Pnb
    $psi.Arguments = "$Cmd `"$file`""
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $proc = [System.Diagnostics.Process]::Start($psi)
    $outTask = $proc.StandardOutput.ReadToEndAsync()
    $errTask = $proc.StandardError.ReadToEndAsync()
    if (-not $proc.WaitForExit($TimeoutSec * 1000)) {
        try { $proc.Kill($true) } catch { }
        $timeouts += [pscustomobject]@{ case = $i; mode = $mode; seed = $seed.Name }
        continue
    }
    $out = $outTask.Result; $err = $errTask.Result
    $all = "$out`n$err"
    if ($all -match 'panicked at|RUST_BACKTRACE|stack overflow') {
        $panics += [pscustomobject]@{ case = $i; mode = $mode; seed = $seed.Name; msg = (($all -split "`n" | Where-Object { $_ -match 'panicked at|stack overflow' }) -join ' | ') }
    }
    if ($proc.ExitCode -notin 0, 1) {
        $badExit += [pscustomobject]@{ case = $i; mode = $mode; exit = $proc.ExitCode; seed = $seed.Name }
    }
}

"用例 $Cases：panic $($panics.Count)，超时 $($timeouts.Count)，异常退出码 $($badExit.Count)"
if ($panics.Count) { '--- panic'; $panics | Format-Table -AutoSize | Out-String -Width 200 }
if ($timeouts.Count) { '--- 超时'; $timeouts | Format-Table -AutoSize | Out-String -Width 200 }
if ($badExit.Count) { '--- 退出码'; $badExit | Format-Table -AutoSize | Out-String -Width 200 }

$fail = $panics.Count + $timeouts.Count + $badExit.Count
if ($fail -gt 0) { exit 1 } else { exit 0 }
