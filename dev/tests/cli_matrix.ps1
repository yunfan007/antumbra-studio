# 命令行可用度矩阵：每条命令跑一次正例、一次错例，记录退出码与用户能看到的东西。
# 用法：pwsh -File dev\tests\cli_matrix.ps1 [-Out ..\cli-matrix.md]
param(
    [string]$Pnb = '',
    [string]$Out = ''
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
if (-not $Pnb) { $Pnb = Join-Path $repo 'target\release\pnb.exe' }
if (-not $Out) { $Out = Join-Path $repo '.ops\review\cli-matrix.md' }
$work = Join-Path $env:TEMP ('pnb-cli-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Path $work -Force | Out-Null

$hello = Join-Path $work 'hello.pnb'
@'
namespace t;

using penumbra.diag as diag;

fn Main() -> Result<(), WinError> {
    diag.trace(w"hi");
    return Ok(());
}
'@ | Set-Content -LiteralPath $hello -Encoding UTF8

$broken = Join-Path $work 'broken.pnb'
@'
namespace t;

fn Main() -> Result<(), WinError> {
    let x = 1;
    return Ok(());
}
'@ | Set-Content -LiteralPath $broken -Encoding UTF8

$empty = Join-Path $work 'empty.pnb'
Set-Content -LiteralPath $empty -Value '' -Encoding UTF8

$cases = @(
    @{ name = 'no args';            args = @() },
    @{ name = '--help';             args = @('--help') },
    @{ name = 'help（旧习惯）';      args = @('help') },
    @{ name = '未知子命令';          args = @('frobnicate') },
    @{ name = '给目录而非文件';      args = @('check', $work) },
    @{ name = '文件不存在';          args = @('check', (Join-Path $work 'nope.pnb')) },
    @{ name = '空文件';             args = @('check', $empty) },
    @{ name = '类型缺失（应给两条改法）'; args = @('check', $broken) },
    @{ name = '正例 check';         args = @('check', $hello) },
    @{ name = '正例 build';         args = @('build', $hello, '-o', (Join-Path $work 'hello.pnbx')) },
    @{ name = '正例 run';           args = @('run', $hello) },
    @{ name = 'run 不存在的 fn';     args = @('run', $hello, '--fn', 'Nope') },
    @{ name = 'dis 正例';           args = @('dis', $hello) },
    @{ name = 'types 正例';         args = @('types', $hello) },
    @{ name = 'abi 正例';           args = @('abi', '-o', (Join-Path $work 'abi')) },
    @{ name = 'toolchain --probe';  args = @('toolchain', '--probe') },
    @{ name = 'lib info 缺文件';     args = @('lib', 'info', (Join-Path $work 'x.pnbdll')) },
    @{ name = 'pack 缺 --image';     args = @('pack') },
    @{ name = 'build --backend 乱填'; args = @('build', $hello, '--backend', 'wasm') },
    @{ name = 'new 缺名字';          args = @('new', 'console') },
    @{ name = 'new 未知模板';        args = @('new', 'webapp', 'X') },
    @{ name = 'new console 正例';    args = @('new', 'console', 'Demo', '-o', (Join-Path $work 'proj')) }
)

$rows = @()
foreach ($c in $cases) {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Pnb
    $psi.WorkingDirectory = $work
    foreach ($a in $c.args) { $psi.ArgumentList.Add($a) }
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $proc = [System.Diagnostics.Process]::Start($psi)
    $so = $proc.StandardOutput.ReadToEndAsync()
    $se = $proc.StandardError.ReadToEndAsync()
    if (-not $proc.WaitForExit(30000)) { try { $proc.Kill($true) } catch { } }
    $sw.Stop()
    $o = $so.Result; $e = $se.Result
    $first = (($o + "`n" + $e) -replace "`r", '' -split "`n" | Where-Object { $_.Trim() -ne '' } | Select-Object -First 2) -join ' ⏎ '
    $advice = if (($o + $e) -match '建议|改法|改成|可以写|出路|提示') { '有' } else { '无' }
    $code = if ($proc.HasExited) { $proc.ExitCode } else { 'TIMEOUT' }
    $rows += [pscustomobject]@{
        用例   = $c.name
        退出码 = $code
        耗时ms = [int]$sw.ElapsedMilliseconds
        有改法 = $advice
        首行   = $first
        输出行 = (($o + "`n" + $e) -split "`n" | Where-Object { $_.Trim() -ne '' }).Count
    }
}

$md = @('# 命令行可用度矩阵', '', "生成时间：$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')", '', '| 用例 | 退出码 | 耗时ms | 有改法 | 输出行 | 首行 |', '| --- | --- | --- | --- | --- | --- |')
foreach ($r in $rows) {
    $first = $r.首行 -replace '\|', '\|'
    $md += "| $($r.用例) | $($r.退出码) | $($r.耗时ms) | $($r.有改法) | $($r.输出行) | $first |"
}
$md += ''
$md += "工作目录：$work"
$md | Set-Content -LiteralPath $Out -Encoding UTF8
Write-Host "矩阵写入 $Out"
$rows | Format-Table -AutoSize 用例, 退出码, 耗时ms, 有改法, 输出行 | Out-String -Width 140
