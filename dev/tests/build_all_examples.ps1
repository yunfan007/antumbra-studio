# 全量「可编译、可运行」冒烟：每个正例都走 build -> .pnbx -> run --image。
# 负例不在此列（它们必须在 check 阶段失败，见 run_examples.ps1）。
$ErrorActionPreference = "Stop"
$env:PNB_TEST_WINDOW_MS = "1200"
$PnB = Join-Path $PSScriptRoot "..\..\target\debug\pnb.exe"
$Root = Join-Path $PSScriptRoot ".."
$Out = Join-Path $Root "build\all"
New-Item -ItemType Directory -Force -Path $Out | Out-Null
Push-Location $Root
$fail = @()
$cases = @(
    @("m1_file", "Ok(())"),
    @("m2_window", "Ok(())"),
    @("m3_guard", "结果 1"),
    @("m5_cycle_ok", "结果 0"),
    @("m7_unannotated", "结果 0"),
    @("m8_layer", "结果 42"),
    @("m9_scope", "Ok(())"),
    @("m13_legacy", "结果 42"),
    @("m14_syntax", "结果 64"),
    @("m15_control", "Ok(())"),
    @("m17_ternary", "结果 99"),
    @("m18_ops", "结果 106"),
    @("m20_impl", "结果 6"),
    @("m21_deinit", "deinit Outer"),
    @("m22_com", "Ok(())"),
    @("m23_root_pinned", "holder built"),
    @("m25_handle_field", "Holder deinit"),
    @("m27_symmetric_ok", "Ok(())"),
    @("m28_deinit_self", "tagged seven"),
    @("m29_retained_param", "after hold"),
    @("m35_dllimport", "dllimport: both paths ok")
)
foreach ($c in $cases) {
    $name = $c[0]
    $want = $c[1]
    $img = Join-Path $Out "$name.pnbx"
    $b = & $PnB build "examples\$name.pnb" -o $img 2>&1
    if ($LASTEXITCODE -ne 0) { $fail += "$name build"; continue }
    # 断言里有 deinit 这类回收日志，默认输出不含，显式要 --stats。
    $r = & $PnB run --image $img --stats 2>&1
    if ($LASTEXITCODE -ne 0) { $fail += "$name run"; continue }
    if (-not (($r | Out-String).Contains($want))) { $fail += "$name expect '$want'" }
}
# 多文件：两个模块链接成一张图，再从整图运行。
$multi = Join-Path $Out "m19_modules.pnbx"
$b = & $PnB build examples\m19_app.pnb examples\m19_math.pnb -o $multi 2>&1
if ($LASTEXITCODE -ne 0) { $fail += "m19 build" }
else {
    $r = & $PnB run --image $multi 2>&1
    if ($LASTEXITCODE -ne 0 -or -not (($r | Out-String).Contains("结果 22"))) { $fail += "m19 run" }
}
# BCL：应用 + 内置 7 个类库模块一起链接成整图。
$bclImg = Join-Path $Out "bcl_demo.pnbx"
$b = & $PnB build examples\bcl_demo.pnb -o $bclImg 2>&1
if ($LASTEXITCODE -ne 0) { $fail += "bcl build" }
else {
    $r = & $PnB run --image $bclImg 2>&1
    if ($LASTEXITCODE -ne 0 -or -not (($r | Out-String).Contains("hello from BCL +append"))) { $fail += "bcl run" }
}
# BCL 类化示例：File / String / List / Dictionary / HttpClient（全部只用内置 BCL）。
$bclClasses = @(
    @("m31_bcl_file", "File class +append"),
    @("m32_string_methods", "Hello Penumbra"),
    @("m33_collections", "99"),
    @("m34_http_client", "Example Domain")
)
foreach ($c in $bclClasses) {
    $name = $c[0]
    $want = $c[1]
    $img = Join-Path $Out "$name.pnbx"
    $b = & $PnB build "examples\$name.pnb" -o $img 2>&1
    if ($LASTEXITCODE -ne 0) { $fail += "$name build"; continue }
    # 断言里有 deinit 这类回收日志，默认输出不含，显式要 --stats。
    $r = & $PnB run --image $img --stats 2>&1
    if ($LASTEXITCODE -ne 0) { $fail += "$name run"; continue }
    if (-not (($r | Out-String).Contains($want))) { $fail += "$name expect '$want'" }
}
# 混合：同一文件同时 import win.kernel32 与 System.IO，证明 BCL 不是 Win32 白名单。
$mixedImg = Join-Path $Out "m30_mixed_imports.pnbx"
$b = & $PnB build examples\m30_mixed_imports.pnb -o $mixedImg 2>&1
if ($LASTEXITCODE -ne 0) { $fail += "m30 build" }
else {
    $r = & $PnB run --image $mixedImg 2>&1
    if ($LASTEXITCODE -ne 0 -or -not (($r | Out-String).Contains("direct kernel32 + bcl"))) { $fail += "m30 run" }
}
# 单文件：把 m21 的整图附加到 pnb 可执行文件尾部，再直接运行生成的 exe。
$packImg = Join-Path $Out "m21_deinit.pnbx"
$packExe = Join-Path $Out "m21_standalone.exe"
$b = & $PnB pack --image $packImg -o $packExe 2>&1
if ($LASTEXITCODE -ne 0) { $fail += "pack build" }
else {
    $r = & $packExe 2>&1
    if ($LASTEXITCODE -ne 0 -or -not (($r | Out-String).Contains("deinit Outer"))) { $fail += "pack run" }
}
Pop-Location
if ($fail.Count -eq 0) {
    Write-Host ("全部可编译并运行：{0} 个单文件 + 1 个双模块整图 + 1 个 BCL 整图 + 4 个 BCL 类示例 + 1 个混合整图 + 1 个自包含 exe（BCL/投影均走内置）" -f $cases.Count) -ForegroundColor Green
    exit 0
}
Write-Host ("失败: {0}" -f ($fail -join ", ")) -ForegroundColor Red
exit 1



