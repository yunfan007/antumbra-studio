<#
  M2 退出条件验收：dev\examples\runnable\*.krt 逐个编译运行，输出与同名 .out 逐字符一致。
  用法：pwsh -NoProfile -File dev\run_examples.ps1 [-Update]
        -Update 用当前实际输出重写 .out（只在人工核对过语义后使用）
#>
param([switch]$Update)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$kc = Join-Path $root 'target\debug\kc.exe'
if (-not (Test-Path $kc)) { throw "找不到 $kc，请先 cargo build" }

$dir = Join-Path $root 'dev\examples\runnable'
$files = Get-ChildItem $dir -Filter *.krt | Sort-Object Name
if ($files.Count -eq 0) { throw "$dir 下没有样例" }

$enc = New-Object System.Text.UTF8Encoding($false)
$fail = 0

foreach ($f in $files) {
    $base = [System.IO.Path]::GetFileNameWithoutExtension($f.Name)
    $gold = Join-Path $dir ($base + '.out')

    $check = & $kc check $f.FullName 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) {
        Write-Host ("[FAIL] {0}  类型检查未通过" -f $base) -ForegroundColor Red
        Write-Host $check
        $fail++
        continue
    }

    $actual = (& $kc run $f.FullName 2>&1 | Out-String) -replace "`r`n", "`n"
    if ($LASTEXITCODE -ne 0) {
        Write-Host ("[FAIL] {0}  运行退出码 {1}" -f $base, $LASTEXITCODE) -ForegroundColor Red
        Write-Host $actual
        $fail++
        continue
    }

    if ($Update) {
        [System.IO.File]::WriteAllText($gold, $actual, $enc)
        Write-Host ("[UPD ] {0}" -f $base) -ForegroundColor Yellow
        continue
    }

    if (-not (Test-Path $gold)) {
        Write-Host ("[FAIL] {0}  缺少基准 {1}" -f $base, (Split-Path -Leaf $gold)) -ForegroundColor Red
        $fail++
        continue
    }

    $want = [System.IO.File]::ReadAllText($gold) -replace "`r`n", "`n"
    if ($actual -ceq $want) {
        Write-Host ("[ OK ] {0}" -f $base) -ForegroundColor Green
    } else {
        Write-Host ("[FAIL] {0}  输出不一致" -f $base) -ForegroundColor Red
        $aw = $actual -split "`n"
        $ww = $want -split "`n"
        $n = [Math]::Max($aw.Count, $ww.Count)
        for ($i = 0; $i -lt $n; $i++) {
            $a = if ($i -lt $aw.Count) { $aw[$i] } else { '<缺>' }
            $w = if ($i -lt $ww.Count) { $ww[$i] } else { '<多>' }
            if ($a -cne $w) { Write-Host ("    第 {0} 行  期望<{1}>  实际<{2}>" -f ($i + 1), $w, $a) }
        }
        $fail++
    }
}

Write-Host ''
if ($fail -eq 0) {
    Write-Host ("全部 {0} 个样例输出逐字符一致" -f $files.Count) -ForegroundColor Green
    exit 0
} else {
    Write-Host ("{0} / {1} 个样例失败" -f $fail, $files.Count) -ForegroundColor Red
    exit 1
}
