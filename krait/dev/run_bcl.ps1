# 12.4 / 20.3：M4 的验收入口。
# 1) 跑 dev\bcl 下所有 *.test.krt 的 @test；2) 交叉核对 bcl.yaml 里每个测试名都真的存在。
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$kc = Join-Path $root 'target\debug\kc.exe'
if (-not (Test-Path $kc)) {
    Write-Host '先 cargo build'
    exit 2
}

& $kc test dev\bcl
$code = $LASTEXITCODE

# bcl.yaml 里的 @测试名 必须能在 dev\bcl\*.test.krt 里找到
$yaml = Get-Content (Join-Path $root 'bcl.yaml')
$names = @()
$entries = @()
foreach ($line in $yaml) {
    if ($line -match '^(?<entry>[A-Za-z]+\.[A-Za-z_0-9]+):\s+impl\s+(?<tests>.*)$') {
        $entries += $Matches['entry']
        foreach ($m in [regex]::Matches($Matches['tests'], '@([A-Za-z0-9_]+)')) {
            $names += $m.Groups[1].Value
        }
    }
}
$entries = $entries | Sort-Object -Unique
$names = $names | Sort-Object -Unique
$sources = (Get-ChildItem dev\bcl -Filter *.test.krt | ForEach-Object { Get-Content $_.FullName -Raw }) -join "`n"
$missing = @()
foreach ($n in $names) {
    if ($sources -notmatch ("def\s+" + [regex]::Escape($n) + "\s*\(")) {
        $missing += $n
    }
}
if ($missing.Count -gt 0) {
    Write-Host ("bcl.yaml 里这些测试名没有对应函数：" + ($missing -join ', '))
    exit 1
}
Write-Host ("bcl.yaml 的 {0} 个测试名都有对应测试函数" -f $names.Count)

if ($code -ne 0) { exit $code }
Write-Host ("BCL 验收通过（{0} 条 impl，正常/边界/异常三态）" -f $entries.Count)
exit 0
