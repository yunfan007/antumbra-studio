# K2 判据的常驻回归：只断言已经过判据的项；未修完的缺口不在脚本里假装通过。
# 用法：pwsh -NoProfile -File dev\run_k2.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$kc = Join-Path $root 'target\debug\kc.exe'
$k2 = Join-Path $root 'dev\spec\k2'
$fail = @()

function Step($name, [scriptblock]$body) {
    try {
        & $body
        Write-Host "  ok   $name" -ForegroundColor Green
    } catch {
        Write-Host "  FAIL $name：$_" -ForegroundColor Red
        $script:fail += $name
    }
}
function Run($file) {
    $out = (& $kc run $file 2>&1) -join "`n"
    if ($LASTEXITCODE -ne 0) { throw "运行失败：$out" }
    return $out
}
function Check-Code($file, $code) {
    $out = (& $kc check $file 2>&1) -join "`n"
    if ($out -notmatch [Regex]::Escape($code)) { throw "没报 $code：$out" }
    return $out
}

Push-Location $root
try {
    Step 'K2-1 块双模：两种写法的 UMBX 逐字节相同' {
        & $kc build (Join-Path $k2 'dual_braces.krt') -o (Join-Path $k2 'dual_braces.umbx') | Out-Null
        & $kc build (Join-Path $k2 'dual_indent.krt') -o (Join-Path $k2 'dual_indent.umbx') | Out-Null
        $a = [IO.File]::ReadAllBytes((Join-Path $k2 'dual_braces.umbx'))
        $b = [IO.File]::ReadAllBytes((Join-Path $k2 'dual_indent.umbx'))
        if ($a.Length -ne $b.Length) { throw "长度不同：$($a.Length) vs $($b.Length)" }
        for ($i = 0; $i -lt $a.Length; $i++) { if ($a[$i] -ne $b[$i]) { throw "第 $i 字节不同" } }
        $o1 = Run (Join-Path $k2 'dual_braces.krt')
        $o2 = Run (Join-Path $k2 'dual_indent.krt')
        if ($o1 -ne $o2) { throw "输出不同：$o1 / $o2" }
        if ($o1 -notmatch 'sum = 3') { throw "输出不对：$o1" }
    }
    Step 'K2-1 混用两个方向都报 K-S001' {
        Check-Code (Join-Path $k2 'mix_indent_brace.krt') 'K-S001' | Out-Null
        Check-Code (Join-Path $k2 'mix_brace_indent.krt') 'K-S001' | Out-Null
    }
    Step 'K2-1 四个边界：空块 / 单语句 if / 空字典 / 括号内换行' {
        if ((Run (Join-Path $k2 'empty_block.krt')).Trim() -ne '') { throw '空块不该有输出' }
        if ((Run (Join-Path $k2 'if_single.krt')).Trim() -ne 'one') { throw '单语句 if 输出不对' }
        if ((Run (Join-Path $k2 'empty_dict.krt')).Trim() -ne 'n = 0') { throw '空字典输出不对' }
        if ((Run (Join-Path $k2 'paren_wrap.krt')).Trim() -ne '1 + 2') { throw '括号内换行输出不对' }
    }
    Step 'K2-2 八种整数类型的上下界（含 int8 的 -128）' {
        $t = @'
def main() returns void {
    int8 a = 127
    int8 b = -128
    uint8 u = 255
    int16 c = 32767
    uint16 d = 65535
    int32 e = 2147483647
    uint32 f = 4294967295
    int g = 9223372036854775807
    print($"a={a} b={b} u={u} c={c} d={d} e={e} f={f} g={g}")
}
'@
        $p = Join-Path $env:TEMP 'k2_bounds.krt'
        Set-Content -NoNewline -Encoding utf8 -Path $p -Value $t
        $o = Run $p
        if ($o -notmatch 'b=-128') { throw "int8 下界不对：$o" }
        if ($o -notmatch 'g=9223372036854775807') { throw "int 上界不对：$o" }
    }
    Step 'K2-2 字面量溢出与无符号收到负数都报 K-T030' {
        Check-Code (Join-Path $k2 'int8_overflow.krt') 'K-T030' | Out-Null
        Check-Code (Join-Path $k2 'uint_negative.krt') 'K-T030' | Out-Null
    }
    Step 'K2-2 64 位边界不 panic：i64 最小值的除法、取模、取负' {
        $o = Run (Join-Path $k2 'int_min.krt')
        if ($o -notmatch 'a/b=-9223372036854775808') { throw "除法不对：$o" }
        if ($o -notmatch 'a%b=0') { throw "取模不对：$o" }
    }
    Step 'K2-2 窄整数按声明宽度回绕，uint 打印不带符号' {
        $t = @'
def main() returns void {
    int8 a = -128
    int8 c = a - 1
    int8 w = 200 as int8
    uint8 u = 255
    uint8 v = u + 1
    int16 m = 32767
    int16 n = m + 1
    uint h = 18446744073709551615
    print($"c={c} w={w} v={v} n={n} h={h}")
}
'@
        $p = Join-Path $env:TEMP 'k2_wrap.krt'
        Set-Content -NoNewline -Encoding utf8 -Path $p -Value $t
        $o = Run $p
        foreach ($want in @('c=127', 'w=-56', 'v=0', 'n=-32768', 'h=18446744073709551615')) {
            if ($o -notmatch [Regex]::Escape($want)) { throw "缺 $want：$o" }
        }
    }
    Step 'K2-6 成员与 static kind：实例方法要接实例，无接收者方法用 static kind' {
        $o = Run (Join-Path $k2 'mark_ok.krt')
        if ($o -notmatch 'p.get\(\)=3') { throw "实例方法不对：$o" }
        $o = Run (Join-Path $k2 'mark_static_call.krt')
        if ($o -notmatch 'twice=42') { throw "static kind 调用不对：$o" }
        Check-Code (Join-Path $k2 'mark_static_field.krt') 'K-T083' | Out-Null
    }
    Step 'K2-10 一个文件 8 个错：报 >=3 条且解析到末尾' {
        $out = (& $kc check (Join-Path $k2 'diag10b.krt') 2>&1) -join "`n"
        $n = ([regex]::Matches($out, '错误 K-')).Count
        if ($n -lt 3) { throw "只报了 $n 条" }
        if ($out -notmatch 'bool g = 1' -and $out -notmatch '：\s*8 个错误') { throw "没解析到最后：$out" }
    }
}
finally {
    Pop-Location
}

if ($fail.Count -eq 0) {
    Write-Host "`nK2 回归通过" -ForegroundColor Green
    exit 0
} else {
    Write-Host "`n失败：$($fail -join ' / ')" -ForegroundColor Red
    exit 1
}
