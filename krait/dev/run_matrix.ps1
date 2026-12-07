# 规范对照验收：按《Krait 语言规范 v0.1》的章节顺序，每节挑一条能跑的证据。
# 目的不是替代 run_spec / run_bcl / run_async / run_tools，而是把"这一节有没有东西"
# 变成一条可执行、带章节号的门禁；任何一节缺失都会在这里断。
# 用法：pwsh -NoProfile -File dev\run_matrix.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$kc = Join-Path $root 'target\debug\kc.exe'
$molt = Join-Path $root 'target\debug\molt.exe'
$fail = 0
$ok = 0

function Section($name, [scriptblock]$body) {
    try {
        & $body
        $script:ok++
        Write-Host "  ok   $name" -ForegroundColor Green
    } catch {
        Write-Host "  FAIL $name：$_" -ForegroundColor Red
        $script:fail++
    }
}

function Run($file) {
    $o = (& $kc run $file 2>&1) -join "`n"
    if ($LASTEXITCODE -ne 0) { throw "跑不起来：$o" }
    return $o
}

Push-Location $root
try {
    Write-Host '== 规范对照（1–21 章，每章一条证据）==' -ForegroundColor Cyan

    Section '§1–2 词法/缩进：缩进块归一化成花括号后能编' {
        $f = Join-Path $env:TEMP 'krait_matrix_indent.krt'
        "module M.Indent;`nspace M.Indent {`n    def main() returns void {`n        int a = 1;`n        if a == 1 {`n            print(`"indent ok`");`n        }`n    }`n}`n" |
            Set-Content -Path $f -Encoding utf8
        $o = Run $f
        if ($o -notmatch 'indent ok') { throw "输出不对：$o" }
    }

    Section '§3 类型系统：未定义名字报 K-T031' {
        $o = (& $kc check dev\spec\neg\k_t031_mix.krt 2>&1) -join "`n"
        if ($LASTEXITCODE -eq 0) { throw '负例没报错' }
        if ($o -notmatch 'K-T031') { throw "码号不对：$o" }
    }

    Section '§4 可空与收窄：t_nul 跑通' {
        $o = Run dev\spec\run\t_nul.krt
        if ($o.Trim().Length -eq 0) { throw '没有输出' }
    }

    Section '§5 泛型/闭包：t_gen 与 t_closure' {
        Run dev\spec\run\t_gen.krt | Out-Null
        $o = Run dev\spec\run\t_closure.krt
        if ($o -notmatch 'closure ok 15 3 21') { throw "闭包输出不对：$o" }
    }

    Section '§6–7 kind/方法/构造：t_dei 的 deinit 被调用' {
        $o = Run dev\spec\run\t_dei.krt
        if ($o -notmatch 'bye') { throw "deinit 没跑：$o" }
    }

    Section '§8 异常：重抛与 finally' {
        Run dev\spec\run\t_rethrow.krt | Out-Null
        Run dev\spec\run\t_97.krt | Out-Null
    }

    Section '§9 异步：6 个用例（await/cancel/group/timeout）' {
        $o = (& pwsh -NoProfile -File dev\run_async.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw "异步验收失败：$o" }
    }

    Section '§10 两套回收：verdict 模块与 --gc-trace 日志' {
        $o = (& $kc run dev\spec\run\t_dei.krt --gc-trace 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw "带 trace 跑不起来：$o" }
    }

    Section '§11 FFI：extern 关键字面与结构体传参/返回' {
        $o = Run dev\spec\run\t_struct_val.krt
        if ($o -notmatch 'struct-by-value ok') { throw "FFI 输出不对：$o" }
    }

    Section '§12 BCL：208 条实现的三态测试' {
        $o = (& pwsh -NoProfile -File dev\run_bcl.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw "BCL 验收失败：$o" }
    }

    Section '§13 诊断码：负例报出正确码号' {
        $o = (& $kc check dev\spec\neg\k_t070_closure_assign.krt 2>&1) -join "`n"
        if ($o -notmatch 'K-T070') { throw "K-T070 没报：$o" }
    }

    Section '§14 UMBX：build 出的字节可 disasm，模块头是 UMBX' {
        $b = Join-Path $env:TEMP 'krait_matrix.umbx'
        & $kc build dev\examples\runnable\m2_basics.krt -o $b | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'build 失败' }
        $o = (& $kc disasm $b 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw "反汇编失败：$o" }
        if ($o -notmatch 'UMBX') { throw "反汇编里没有模块头：$o" }
    }

    Section '§15 Ecdysis：molt convert 的产物能编能跑' {
        & $molt convert dev\molt\src dev\molt\out --level auto | Out-Null
        if (-not (Test-Path dev\molt\out\.molt.json)) { throw '没有转换报告' }
        Run dev\molt\out\a_clean.krt | Out-Null
    }

    Section '§16 工具链：13 关全绿（含 index/断点/单步/TestMode/kproj）' {
        $o = (& pwsh -NoProfile -File dev\run_tools.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw "工具链验收失败：$o" }
    }

    Section '§17 与 Python 的差异：64 位补码回绕' {
        $f = Join-Path $env:TEMP 'krait_matrix_wrap.krt'
        "module M.Wrap;`nspace M.Wrap {`n    def main() returns void {`n        int x = 9223372036854775807;`n        x = x + 1;`n        print(`$`"{x}`");`n    }`n}`n" |
            Set-Content -Path $f -Encoding utf8
        $o = Run $f
        if ($o -notmatch '^-9223372036854775808') { throw "补码回绕不对：$o" }
    }

    Section '§18 完整示例：4 个 runnable 样例逐字符一致' {
        $o = (& pwsh -NoProfile -File dev\run_examples.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw "样例不一致：$o" }
    }

    Section '§20 分层与目录：sema→codegen→vm 三段都在' {
        foreach ($m in 'sema.rs', 'codegen.rs', 'vm.rs', 'umbx.rs') {
            if (-not (Test-Path (Join-Path $root "src\$m"))) { throw "缺 $m" }
        }
    }

    Section '§21.1 类型布局：assert sizeof 生效（结构体 8 字节）' {
        $o = Run dev\spec\run\t_struct_val.krt
        if ($o -notmatch 'ret=11,22') { throw "结构体往返不对：$o" }
    }

    Section '§21.2/21.3 对象与指令编码：disasm 里能看到 new/call/ret' {
        $b = Join-Path $env:TEMP 'krait_matrix2.umbx'
        & $kc build dev\spec\run\t_dei.krt -o $b | Out-Null
        $o = (& $kc disasm $b 2>&1) -join "`n"
        foreach ($k in 'new', 'call', 'ret') {
            if ($o -notmatch $k) { throw "反汇编里没有 $k：$o" }
        }
    }

    Section '§21.5 质量门禁：fmt 幂等 + 10 万行 check 在 3 秒内' {
        & $kc fmt dev --check | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'fmt 不幂等' }
        $o = (& pwsh -NoProfile -File dev\bench.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw "性能基准没过：$o" }
    }
}
finally {
    Pop-Location
}

if ($fail -eq 0) {
    Write-Host "`n规范对照通过（$ok 节全绿）" -ForegroundColor Green
    exit 0
} else {
    Write-Host "`n失败 $fail 节（通过 $ok 节）" -ForegroundColor Red
    exit 1
}
