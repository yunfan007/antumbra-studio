# 一条命令复算第九章验收表里的数字。
# 用法：pwsh -File dev\tools\verify-all.ps1 [-SkipKrait] [-SkipExamples]
# 输出每段带 [SECTION 名]，报告里的数字按段名引用即可。
param(
    [switch]$SkipKrait,
    [switch]$SkipExamples
)

$ErrorActionPreference = 'Continue'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
Set-Location $root
$logDir = Join-Path $root '.ops\log\verify'
New-Item -ItemType Directory -Force $logDir | Out-Null
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$problems = @()

function Section([string]$name) { "`n[SECTION $name]" }

# ---------------------------------------------------------------- 单测
Section 'unit-tests'
$testLog = Join-Path $logDir "cargo-test-$stamp.txt"
# IDE 测试会起 egui 上下文并再 spawn 编译器：8 路并发时偶发子进程 0xC0000142，
# 与代码无关。门禁用单线程跑，结果稳定且总耗时只多两秒。
cargo test -- --test-threads=1 2>&1 | Tee-Object -FilePath $testLog | Out-Null
$passLines = Select-String -Path $testLog -Pattern 'test result: ok\. (\d+) passed'
$sum = 0
foreach ($m in $passLines) { $sum += [int]$m.Matches[0].Groups[1].Value }
$passLines | ForEach-Object { $_.Line.Trim() }
"unit_total=$sum  (三段之和; 基线 126)"
$failLines = Select-String -Path $testLog -Pattern 'failed; [1-9]' 
if ($failLines) { $problems += 'unit-tests: 有失败'; $failLines | ForEach-Object { $_.Line } }

# ---------------------------------------------------------------- 示例
Section 'examples'
$exLog = Join-Path $logDir "run-examples-$stamp.txt"
if ($SkipExamples) {
    'skipped'
} else {
    pwsh -NoProfile -File dev\tests\run_examples.ps1 2>&1 | Tee-Object -FilePath $exLog | Out-Null
    $tail = Get-Content $exLog -Tail 6
    $tail
    $caseLines = Select-String -Path dev\tests\run_examples.ps1 -Pattern '^\s*Run-Case'
    "case_total=$($caseLines.Count)  (基线 80；含教程第 13 章窗口/单文件用例)"
    $native = Select-String -Path dev\tests\run_examples.ps1 -Pattern 'Assert' |
        Where-Object { $_.Line -match '\.asm|\.abi|\.obj|native|\.rt\.c|\.com\.c|\.h"' }
    "native_asserts=$($native.Count)  (基线 26；口径同 baseline-ledger：针对原生产物的 Assert 行)"
    if (-not ($tail -match '全部通过')) { $problems += 'examples: 末行不是“全部通过”' }
}

# ---------------------------------------------------------------- 根集完整性
# 裁决的“活引用”判据必须覆盖任务表、已完成任务的结果、Root/Pinned 代持与外部回指。
# 漏一个根 = 把活对象当垃圾拆 = 释放后使用，任何功能测试都查不出来。
Section 'gc-roots'
$rootLog = Join-Path $logDir "gc-roots-$stamp.txt"
pwsh -NoProfile -File dev\tests\run_gc_roots.ps1 2>&1 | Tee-Object -FilePath $rootLog | Out-Null
Get-Content $rootLog -Tail 5
if (-not ((Get-Content $rootLog -Raw) -match '全部通过')) { $problems += 'gc-roots: 根集回归未通过' }

# ---------------------------------------------------------------- 诊断码目录
Section 'diag-catalog'
$cat = pwsh -NoProfile -File dev\tests\check_diag_catalog.ps1 2>&1
$cat | Select-Object -Last 3
if (-not ($cat -match '诊断码目录一致')) { $problems += 'diag-catalog: 码表与实现不一致' }

# ---------------------------------------------------------------- 规范镜像
Section 'spec-mirror'
$dump = pwsh -NoProfile -File dev\tools\docx\dump_spec.ps1 -Check 2>&1
$dump | Select-Object -Last 6
if (-not ($dump -match '(偏差|diff)[^0-9]*0\b|零差异')) { $problems += 'spec-mirror: -Check 未见零差异' }

# ---------------------------------------------------------------- Krait
Section 'krait'
if ($SkipKrait) {
    'skipped'
} else {
    $kLog = Join-Path $logDir "krait-runall-$stamp.txt"
    pwsh -NoProfile -File krait\dev\run_all.ps1 2>&1 | Tee-Object -FilePath $kLog | Out-Null
    Get-Content $kLog -Tail 24
    $okCount = (Select-String -Path $kLog -Pattern '关.*(OK|通过|绿)' -AllMatches).Count
    "krait_gate_hits=$okCount"
    if (Select-String -Path $kLog -Pattern '失败|FAIL') { $problems += 'krait: 输出里有失败字样' }
}

# ---------------------------------------------------------------- 类型名
Section 'type-names'
$srcHits = rg -n --pcre2 '\b(i8|i16|i32|i64|u8|u16|u32|u64|f32|f64|int64|uint64|float64)\b' -g '*.pnb' -g '*.krt' -g '!legacy_*' . 2>&1
$srcCount = ($srcHits | Where-Object { $_ -match ':\d+:' }).Count
"lang_sources_hits=$srcCount  (允许：0 或仅在负例夹具)"
$strHits = rg -n '"(i8|i16|i32|i64|u8|u16|u32|u64|f32|f64|int64|uint64|float64)"' src krait\src 2>&1
$strCount = ($strHits | Where-Object { $_ -match ':\d+:' }).Count
"string_literals_hits=$strCount"
if ($strHits) { $strHits | Select-Object -First 10 }

Section 'fix-types'
& "$root\target\debug\pnb.exe" fix-types --check src dev\examples dev\spec 2>&1 | Select-Object -Last 6

# ---------------------------------------------------------------- C ABI
# 运行库 + 整图打成自包含 DLL，宿主 LoadLibrary 后按名字调函数：这是“VM 当库用”的唯一保证。
Section 'c-abi'
$abiLog = Join-Path $logDir "abi-dll-$stamp.txt"
pwsh -NoProfile -File dev\tests\abi_dll.ps1 2>&1 | Tee-Object -FilePath $abiLog | Out-Null
Get-Content $abiLog -Tail 4
if (-not ((Get-Content $abiLog -Raw) -match 'C ABI 通过')) { $problems += 'c-abi: 自包含 DLL 调用未通过' }

# `pnb cabi` 的形态：一层薄转发 + 尾部整图，C 侧按函数名直调，执行仍在 VM。
Section 'cabi-program'
$cabiLog = Join-Path $logDir "cabi-program-$stamp.txt"
pwsh -NoProfile -File dev\tests\cabi_program.ps1 2>&1 | Tee-Object -FilePath $cabiLog | Out-Null
Get-Content $cabiLog -Tail 3
if (-not ((Get-Content $cabiLog -Raw) -match 'C ABI 程序通过')) { $problems += 'cabi-program: 程序 DLL 直调未通过' }

# ---------------------------------------------------------------- 收口
Section 'summary'
"problems=$($problems.Count)"
$problems | ForEach-Object { " - $_" }
"log_dir=$logDir"


