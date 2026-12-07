# 一条命令跑完全部验收门禁（除 Baily 的五个数字，那属于被排除的验证程序）。
# 用法：pwsh -NoProfile -File dev\run_all.ps1
# 退出码 0 = 全绿；任一关失败就非零，并打印是哪一关。
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$kc = Join-Path $root 'target\debug\kc.exe'
$fail = @()

function Gate($name, [scriptblock]$body) {
    Write-Host "`n=== $name ===" -ForegroundColor Cyan
    try {
        & $body
        Write-Host "  ok   $name" -ForegroundColor Green
    } catch {
        Write-Host "  FAIL $name：$_" -ForegroundColor Red
        $script:fail += $name
    }
}

Push-Location $root
try {
    Gate 'cargo test（33 个单测）' {
        $o = (cargo test 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw 'cargo test 失败' }
        if ($o -notmatch 'test result: ok') { throw '没有 test result: ok' }
    }
    Gate 'run_spec（负例码号 + 正例 + 运行样例）' {
        $o = (& pwsh -NoProfile -File dev\run_spec.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw ($o -split "`n" | Select-Object -Last 1) }
    }
    Gate 'run_examples（5 个 runnable 逐字符一致）' {
        $o = (& pwsh -NoProfile -File dev\run_examples.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw ($o -split "`n" | Select-Object -Last 1) }
    }
    Gate 'run_bcl（208 条实现的三态测试）' {
        $o = (& pwsh -NoProfile -File dev\run_bcl.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw ($o -split "`n" | Select-Object -Last 1) }
    }
    Gate 'run_async（9.7 六个用例）' {
        $o = (& pwsh -NoProfile -File dev\run_async.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw ($o -split "`n" | Select-Object -Last 1) }
    }
    Gate 'run_tools（16 关：fmt/doc/pkg 四码/cbyte/molt/index/断点/单步/TestMode/kproj/外壳）' {
        $o = (& pwsh -NoProfile -File dev\run_tools.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw ($o -split "`n" | Select-Object -Last 1) }
    }
    Gate 'run_matrix（规范 1–21 章每章一条证据）' {
        $o = (& pwsh -NoProfile -File dev\run_matrix.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw ($o -split "`n" | Select-Object -Last 1) }
    }
    Gate 'run_k2（K2 判据：双模/边界/整数上下界/诊断多错）' {
        $o = (& pwsh -NoProfile -File dev\run_k2.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw ($o -split "`n" | Select-Object -Last 1) }
    }
    Gate 'run_gc（10.2.1 TRYREAP + 按成员试删除，5 条）' {
        $o = (& pwsh -NoProfile -File dev\run_gc.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw ($o -split "`n" | Select-Object -Last 1) }
    }
    Gate 'cabi（`kc cabi` 产物被宿主按名字直调）' {
        $o = (& pwsh -NoProfile -File dev\tests\cabi_program.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw ($o -split "`n" | Select-Object -Last 2) }
        if ($o -notmatch 'C ABI 程序通过') { throw '没有看到通过标记' }
    }
    Gate 'fmt --check（242 个文件格式一致）' {
        & $kc fmt dev --check | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'fmt 不幂等' }
    }
    Gate 'bench（16.2 的 10 万行 3 秒底线 + 1 GB 读写）' {
        $o = (& pwsh -NoProfile -File dev\bench.ps1 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw ($o -split "`n" | Select-Object -Last 1) }
        Write-Host (($o -split "`n" | Where-Object { $_ -match 'kc check|1 GB|运行期' }) -join "`n")
    }
}
finally {
    Pop-Location
}

if ($fail.Count -eq 0) {
    Write-Host "`n全部门禁通过（11 关）" -ForegroundColor Green
    exit 0
} else {
    Write-Host "`n失败：$($fail -join ' / ')" -ForegroundColor Red
    exit 1
}


