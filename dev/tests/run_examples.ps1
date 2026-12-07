# Penumbra 示例回归（PowerShell 7）
#
# 用法：在 dev 目录执行
#   pwsh -File tests/run_examples.ps1
#
# 每个用例只断言“可观察行为”：退出码 + 关键输出片段。
# 之所以不比对整段输出，是为了让 trace 文案可以改而不误伤回归。

$ErrorCode = 0
$env:PNB_TEST_WINDOW_MS = "1200"
$Fail = @()
$Repo = Resolve-Path (Join-Path $PSScriptRoot "..\..")
$Dev = Resolve-Path (Join-Path $PSScriptRoot "..")
$PnB = Join-Path $Repo "target\debug\pnb.exe"
Push-Location $Dev

function Assert($name, $cond, $detail) {
    if ($cond) {
        Write-Host ("  ok   {0}" -f $name)
    } else {
        Write-Host ("  FAIL {0}  {1}" -f $name, $detail) -ForegroundColor Red
        $script:ErrorCode = 1
        $script:Fail += $name
    }
}

function Run-Case($label, $cmdArgs, $wantExit, $mustContain, $mustNotContain) {
    $out = & $PnB @cmdArgs 2>&1 | Out-String
    $code = $LASTEXITCODE
    Assert "$label 退出码 $wantExit" ($code -eq $wantExit) "实际 $code"
    foreach ($m in $mustContain) {
        Assert "$label 含 `"$m`"" ($out.Contains($m)) "输出里没有"
    }
    if ($mustNotContain) {
        Assert "$label 不含 `"$mustNotContain`"" (-not $out.Contains($mustNotContain)) "输出里出现了"
    }
    return $out
}

Write-Host "== 前端与链接期 =="
Run-Case "m1 check" @("check", "examples\m1_file.pnb", "--proj", "..\proj") 0 @("检查通过") $null | Out-Null
Run-Case "m4 未声明成环" @("check", "examples\m4_cycle_bad.pnb", "--proj", "..\proj") 0 @("UM-W001", "0 个错误") $null | Out-Null
Run-Case "m5 cycle(accepted)" @("check", "examples\m5_cycle_ok.pnb", "--proj", "..\proj") 0 @("检查通过") "XL-E004" | Out-Null
Run-Case "m6 双重移交" @("check", "examples\m6_linear.pnb", "--proj", "..\proj") 1 @("XL-E001") $null | Out-Null
Run-Case "m10 exclusive 成环" @("check", "examples\m10_exclusive_cycle.pnb", "--proj", "..\proj") 1 @("UM-E001", "XL-E004") $null | Out-Null
Run-Case "m11 exclusive 第二所有者" @("check", "examples\m11_two_owners.pnb", "--proj", "..\proj") 1 @("UM-E002") $null | Out-Null
Run-Case "m12 safe 成环" @("check", "examples\m12_safe_cycle.pnb", "--proj", "..\proj") 1 @("UM-E003") $null | Out-Null
Run-Case "m13 C# 兼容签名" @("run", "examples\m13_legacy.pnb", "--proj", "..\proj") 0 @("结果 42") $null | Out-Null
Run-Case "m44 已取消的 auto" @("check", "examples\m44_removed.pnb", "--proj", "..\proj") 1 @("auto", "var") $null | Out-Null
Run-Case "m45 窄整数在赋值/传参/返回处回绕" @("run", "examples\m45_width.pnb", "--proj", "..\proj") 0 @("a=-128", "b=-128", "收到 -128", "u=0", "wide=-2147483648") "a=128" | Out-Null
Run-Case "legacy 无类型 let" @("check", "examples\legacy_let_untyped.pnb", "--proj", "..\proj") 1 @("PN-S001", "var n = 1") $null | Out-Null
Run-Case "legacy var 带类型" @("check", "examples\legacy_var_typed.pnb", "--proj", "..\proj") 1 @("var", "不接受类型标注") $null | Out-Null
Run-Case "m7 未标注类型" @("check", "examples\m7_unannotated.pnb", "--proj", "..\proj") 0 @("UM-W001", "0 个错误") $null | Out-Null
Run-Case "legacy 字段 C# 顺序" @("check", "examples\legacy_field_decl.pnb", "--proj", "..\proj") 1 @("PN-S001", "x: int32") $null | Out-Null
Run-Case "legacy 类型名 i8" @("check", "examples\legacy_type_i8.pnb", "--proj", "..\proj") 1 @("PN-T101", "想写 int8？") $null | Out-Null
Run-Case "legacy 美元插值" @("check", "examples\legacy_dollar_interp.pnb", "--proj", "..\proj") 1 @("PN-L001", "反引号模板串") $null | Out-Null
Run-Case "legacy 类型名 i16" @("check", "examples\legacy_type_i16.pnb", "--proj", "..\proj") 1 @("PN-T101", "想写 int16？") $null | Out-Null
Run-Case "legacy 类型名 i32" @("check", "examples\legacy_type_i32.pnb", "--proj", "..\proj") 1 @("PN-T101", "想写 int32？") $null | Out-Null
Run-Case "legacy 类型名 i64" @("check", "examples\legacy_type_i64.pnb", "--proj", "..\proj") 1 @("PN-T101", "想写 int？") $null | Out-Null
Run-Case "legacy 类型名 u8" @("check", "examples\legacy_type_u8.pnb", "--proj", "..\proj") 1 @("PN-T101", "想写 uint8？") $null | Out-Null
Run-Case "legacy 类型名 u16" @("check", "examples\legacy_type_u16.pnb", "--proj", "..\proj") 1 @("PN-T101", "想写 uint16？") $null | Out-Null
Run-Case "legacy 类型名 u32" @("check", "examples\legacy_type_u32.pnb", "--proj", "..\proj") 1 @("PN-T101", "想写 uint32？") $null | Out-Null
Run-Case "legacy 类型名 u64" @("check", "examples\legacy_type_u64.pnb", "--proj", "..\proj") 1 @("PN-T101", "想写 uint？") $null | Out-Null
Run-Case "legacy 类型名 f32" @("check", "examples\legacy_type_f32.pnb", "--proj", "..\proj") 1 @("PN-T101", "想写 float32？") $null | Out-Null
Run-Case "legacy 类型名 f64" @("check", "examples\legacy_type_f64.pnb", "--proj", "..\proj") 1 @("PN-T101", "想写 float？") $null | Out-Null
Run-Case "legacy 类型名 int64" @("check", "examples\legacy_type_int64.pnb", "--proj", "..\proj") 1 @("PN-T101", "想写 int？") $null | Out-Null
Run-Case "legacy 类型名 uint64" @("check", "examples\legacy_type_uint64.pnb", "--proj", "..\proj") 1 @("PN-T101", "想写 uint？") $null | Out-Null
Run-Case "legacy 类型名 float64" @("check", "examples\legacy_type_float64.pnb", "--proj", "..\proj") 1 @("PN-T101", "想写 float？") $null | Out-Null
Run-Case "类型名正例" @("run", "examples\type_names_ok.pnb", "--proj", "..\proj") 0 @("结果 13") $null | Out-Null
Run-Case "as 宽度语义" @("run", "examples\cast_width.pnb", "--proj", "..\proj") 0 @("keep=639290968000000000", "u8=255", "s16=-1", "s32=-1294967296", "u32=4294967295", "cast ok") $null | Out-Null

Write-Host "== 字节码运行器（C# 主导语法） =="
Run-Case "m1 文件链" @("run", "examples\m1_file.pnb", "--proj", "..\proj", "--stats") 0 @("Ok(())", "close File#") $null | Out-Null
Run-Case "m2 窗口链" @("run", "examples\m2_window.pnb", "--proj", "..\proj", "--stats") 0 @("Ok(())", "dispatch message") $null | Out-Null
Run-Case "m3 guard" @("run", "examples\m3_guard.pnb", "--proj", "..\proj", "--stats") 0 @("结果 1", "unwind to guard handler") $null | Out-Null
Run-Case "m8 layer" @("run", "examples\m8_layer.pnb", "--proj", "..\proj") 0 @("结果 42") $null | Out-Null
Run-Case "m9 作用域关闭" @("run", "examples\m9_scope.pnb", "--proj", "..\proj", "--stats") 0 @("Ok(())", "close File#") $null | Out-Null
Run-Case "m14 语法展示" @("run", "examples\m14_syntax.pnb", "--proj", "..\proj") 0 @("结果 64") $null | Out-Null
Run-Case "m17 三元" @("run", "examples\m17_ternary.pnb", "--proj", "..\proj") 0 @("结果 99") $null | Out-Null
Run-Case "m18 复合赋值与 for" @("run", "examples\m18_ops.pnb", "--proj", "..\proj") 0 @("结果 106") $null | Out-Null
Run-Case "m15 C# 控制流" @("run", "examples\m15_control.pnb", "--proj", "..\proj", "--stats") 0 @("Ok(())", "m15: loops ok", "close File#") $null | Out-Null
Run-Case "m19 跨模块" @("run", "examples\m19_app.pnb", "examples\m19_math.pnb", "--proj", "..\proj") 0 @("结果 22") $null | Out-Null
Run-Case "m19 反序 + --fn" @("run", "examples\m19_math.pnb", "examples\m19_app.pnb", "--proj", "..\proj", "--fn", "Main") 0 @("结果 22") $null | Out-Null
Run-Case "m20 impl 方法" @("run", "examples\m20_impl.pnb", "--proj", "..\proj") 0 @("结果 6") $null | Out-Null

Write-Host "== deinit / COM / 生命周期 =="
Run-Case "m21 deinit 执行" @("run", "examples\m21_deinit.pnb", "--proj", "..\proj") 0 @("bury begin", "deinit Tracked", "after Bury", "deinit Outer") $null | Out-Null
Run-Case "m22 COM 引用计数" @("run", "examples\m22_com.pnb", "--proj", "..\proj", "--stats") 0 @("com AddRef", "com QueryInterface", "42", "com Release") $null | Out-Null
Run-Case "m23 句柄角色来源推断" @("run", "examples\m23_root_pinned.pnb", "--proj", "..\proj", "--stats") 0 @("com AddRef", "com Release", "after clone", "holder built") $null | Out-Null
Run-Case "旧写法 Retained 拒绝" @("check", "examples\legacy_handle_role.pnb", "--proj", "..\proj") 1 @("PN-H001", "handle<T>") $null | Out-Null
Run-Case "m24 暴露类型含强引用" @("check", "examples\m24_pinned_bad.pnb", "--proj", "..\proj") 1 @("XL-E004") $null | Out-Null
Run-Case "m25 字段句柄析构" @("run", "examples\m25_handle_field.pnb", "--proj", "..\proj", "--stats") 0 @("Holder deinit", "close File#") $null | Out-Null
Run-Case "m26 对称持有" @("check", "examples\m26_symmetric_com.pnb", "--proj", "..\proj") 1 @("XL-E004", "handle<IUnknown>") $null | Out-Null
Run-Case "m27 对称持有豁免" @("check", "examples\m27_symmetric_ok.pnb", "--proj", "..\proj") 0 @("检查通过") $null | Out-Null
Run-Case "m28 deinit 接收者" @("run", "examples\m28_deinit_self.pnb", "--proj", "..\proj", "--stats") 0 @("before exit", "drop Tagged", "tagged seven") $null | Out-Null
Run-Case "m29 handle 传参" @("run", "examples\m29_retained_param.pnb", "--proj", "..\proj", "--stats") 0 @("com Release #1 -> 0", "after hold") $null | Out-Null
Run-Case "m30 直接 Win32 + BCL" @("run", "examples\m30_mixed_imports.pnb") 0 @("direct kernel32 + bcl", "both paths reachable") $null | Out-Null

Run-Case "m34 move 进容器/异步/局部" @("run", "examples\m34_move_async.pnb", "--proj", "..\proj") 0 @("consume begin", "move async ok", "结果 Ok(())") $null | Out-Null

Write-Host "== 内置基础类库（BCL） =="
Run-Case "BCL 内置模块可用" @("check", "examples\bcl_demo.pnb") 0 @("检查通过", "0 个错误") $null | Out-Null
Run-Case "BCL 端到端（无 --bcl/--proj）" @("run", "examples\bcl_demo.pnb") 0 @("hello from BCL +append", "结果 Ok(())", "1024", "6", "22") $null | Out-Null
Run-Case "File 类" @("run", "examples\m31_bcl_file.pnb") 0 @("File class +append", "true", "false", "结果 Ok(())") $null | Out-Null
Run-Case "String 方法" @("run", "examples\m32_string_methods.pnb") 0 @("18", "Hello Penumbra", "  HELLO PENUMBRA  ", "结果 Ok(())") $null | Out-Null
Run-Case "List 与 Dictionary" @("run", "examples\m33_collections.pnb") 0 @("15", "99", "true", "结果 Ok(())") $null | Out-Null
Run-Case "字符串 COW 值语义" @("run", "examples\\str_cow.pnb", "--stats") 0 @("base-b", "xyz", "20000", "a", "hello penumbra!", "字符串 拷贝 6 / 原地 20003", "结果 0") $null | Out-Null
Run-Case "HttpClient 类" @("run", "examples\m34_http_client.pnb") 0 @("true", "结果 Ok(())") $null | Out-Null
Run-Case "m35 DllImport 直连" @("run", "examples\m35_dllimport.pnb") 0 @("dllimport: both paths ok", "结果 Ok(())") $null | Out-Null
Run-Case "m36 WinForms 控件与事件" @("run", "examples\m36_winforms.pnb") 0 @("winforms: controls ready", "结果 Ok(())") $null | Out-Null
Run-Case "m37 内联 C++ 默认拒绝" @("check", "examples\m37_unsafe_cpp.pnb") 1 @("PN-U001", "allow_unsafe") $null | Out-Null
Run-Case "m37 内联 C++ 允许运行" @("run", "examples\m37_unsafe_cpp.pnb", "--allow-unsafe") 0 @("cpp: add ok", "cpp: loop ok", "结果 Ok(())") $null | Out-Null
Run-Case "m40 属性与插值" @("run", "examples\m40_modern.pnb") 0 @("结果 Ok(())", "的两倍是 14") $null | Out-Null
Run-Case "m41 unless/until/区间循环" @("run", "examples\m41_flow.pnb") 0 @("total=40 down=15 k=0 判定=正数", "结果 Ok(())") $null | Out-Null
Run-Case "字符串 + 拼接被拒" @("check", "examples\reject_str_plus.pnb") 1 @('字符串不能用 `+` 拼接', "PN-E002") $null | Out-Null
Run-Case "auto 被拒并给出新写法" @("check", "examples\reject_auto.pnb") 1 @('`auto` 已取消', "var name") $null | Out-Null
Run-Case "mut 被拒并给出新写法" @("check", "examples\reject_mut.pnb") 1 @('`mut` 已取消', "17.2") $null | Out-Null

Write-Host "== 泛型 / async / 内联 C++ =="
Run-Case "泛型函数与泛型结构体" @("run", "examples\generic.pnb") 0 @("boxed", "40000", "46", "结果 0") $null | Out-Null
Run-Case "async/await 调度器" @("run", "examples\\async_task.pnb", "--stats") 0 @("220", "任务 派生 10 / 切换 17", "结果 0") $null | Out-Null
Run-Case "m37b C++ 标量子集" @("run", "examples\m37b_cpp_subset.pnb", "--allow-unsafe") 0 @("11", "23", "46", "15", "12", "5", "18", "9", "结果 Ok(())") $null | Out-Null

Write-Host "== 产物与二次执行 =="
Run-Case "build m1" @("build", "examples\m1_file.pnb", "--proj", "..\proj", "-o", "build\m1_file.pnbx") 0 @("写入 build\m1_file.pnbx") $null | Out-Null
Assert "pnbx 存在" (Test-Path -LiteralPath "build\m1_file.pnbx") "没有产物"
Assert "pnbo 存在" (Test-Path -LiteralPath "build\m1_file.pnbo") "没有模块产物"
Run-Case "从整图运行" @("run", "--image", "build\m1_file.pnbx") 0 @("Ok(())") $null | Out-Null
Run-Case "build m19 多模块" @("build", "examples\m19_app.pnb", "examples\m19_math.pnb", "--proj", "..\proj", "-o", "build\m19_modules.pnbx") 0 @("写入 build\m19_modules.pnbx") $null | Out-Null
Run-Case "多模块整图运行" @("run", "--image", "build\m19_modules.pnbx") 0 @("结果 22") $null | Out-Null

Write-Host "== 窗口与单文件发布（教程第 13 章） =="
Run-Case "t13 窗口程序" @("run", "examples\tutorial\t13_window.pnb") 0 @("结果 Ok(())") $null | Out-Null
Run-Case "build --exe --icon 单文件" @("build", "examples\tutorial\t13_window.pnb", "--exe", "build\t13_app.exe", "--icon", "..\assets\dfrisc-ide.ico") 0 @("图标：写入", "打包 build\t13_app.exe") $null | Out-Null
if (Test-Path -LiteralPath "build\t13_app.exe") {
    $exeBytes = [System.IO.File]::ReadAllBytes((Resolve-Path "build\t13_app.exe"))
    $magic = [System.Text.Encoding]::ASCII.GetString($exeBytes[($exeBytes.Length - 16)..($exeBytes.Length - 9)])
    $imgLen = [BitConverter]::ToUInt64($exeBytes, $exeBytes.Length - 8)
    Assert "单文件 exe 尾标记 PNBEXE01" ($magic -eq "PNBEXE01") "实际 $magic"
    Assert "单文件 exe 带非空整图" ($imgLen -gt 1000) "整图长度 $imgLen"
    & ".\build\t13_app.exe" 2>&1 | Out-Null
    Assert "单文件 exe 独立运行退出码 0" ($LASTEXITCODE -eq 0) "实际 $LASTEXITCODE"
} else {
    Assert "单文件 exe 存在" $false "没有产物"
}
Run-Case "无 --icon 打包沿用基座图标" @("build", "examples\tutorial\t13_window.pnb", "--exe", "build\t13_plain.exe") 0 @("打包 build\t13_plain.exe") "图标：写入" | Out-Null
Remove-Item -LiteralPath "build\t13_app.exe","build\t13_plain.exe" -ErrorAction SilentlyContinue

Write-Host "== 反汇编 =="
$dis = Run-Case "dis m1" @("dis", "examples\m1_file.pnb", "--proj", "..\proj", "--fn", "Main") 0 @("fn Main", "call.proj", "ret") $null
Assert "dis 含关闭点" ($dis.Contains("close.slot")) "没有 close.slot"

Write-Host "== 原生 x64 后端（v3 产物） =="
$nat = Run-Case "build native_abi3" @("build", "examples\native_abi3.pnb", "--backend", "native", "-o", "build\native_abi3_regress.asm") 0 @("写入 build\native_abi3_regress.asm", "导出 14 个 C ABI 符号", "penumbra-native-abi-v3") $null
Assert "原生 .asm 有结构体返回出参" ((Get-Content -Raw "build\native_abi3_regress.asm").Contains("pnb_native_abi3_Swap PROC")) "缺少 Swap"
$h = Get-Content -Raw "build\native_abi3_regress.h"
Assert "原生头文件 sret 签名" ($h.Contains("void pnb_native_abi3_Swap(pnb_s_Pair * _ret, pnb_s_Pair * p);")) "签名不对"
Assert "原生头文件字符串指针" ($h.Contains("const wchar_t * pnb_native_abi3_Echo(const wchar_t * s);") -or $h.Contains("const wchar_t * pnb_native_abi3_LabelOf(pnb_s_Named * n);")) "缺少字符串指针声明"
Assert "原生头文件 struct 布局" ($h.Contains("alignas(8) double x;")) "缺少 alignas(8) 字段"
$mf = Get-Content -Raw "build\native_abi3_regress.abi.json"
Assert "清单含投影导入" ($mf.Contains("user32.dll!GetSystemMetrics")) "缺少 imports 条目"
Assert "清单含结构体槽布局" ($mf.Contains("field_slot_8_bytes")) "缺少 struct_layout"
$hasMl = Test-Path "build\native_abi3_regress.obj"
if ($hasMl) {
    Assert "原生编译自动汇编出 .obj" $true ""
} else {
    $hint = ($nat -join "`n")
    Assert "原生编译自动汇编出 .obj（或给出明确未汇编原因）" ($hint.Contains("未自动汇编")) "既没有 .obj 也没有提示原因"
}
Remove-Item -LiteralPath "build\native_abi3_regress.asm","build\native_abi3_regress.h","build\native_abi3_regress.abi.json","build\native_abi3_regress.obj" -ErrorAction SilentlyContinue

Write-Host "== 原生 x64 后端（v3 聚合语义） =="
$v3 = Run-Case "build native_v3" @("build", "examples\native_v3.pnb", "--backend", "native", "-o", "build\native_v3_regress.asm") 0 @("导出 14 个 C ABI 符号", "penumbra-native-abi-v3") $null
$v3asm = Get-Content -Raw "build\native_v3_regress.asm"
Assert "v3 .asm 有枚举 switch" ($v3asm.Contains("pnb_t_Next PROC")) "缺少 Next"
Assert "v3 .asm 有 try/catch" ($v3asm.Contains("catch")) "缺少 catch 标签"
Assert "v3 .asm 有 impl 方法符号" ($v3asm.Contains("pnb_t_Pair__Flip PROC")) "缺少 Pair.Flip"
$v3h = Get-Content -Raw "build\native_v3_regress.h"
Assert "v3 头文件枚举带 tag 槽" ($v3h.Contains("struct pnb_s_Color {") -and $v3h.Contains("std::int64_t _tag;")) "缺少 _tag"
Assert "v3 头文件 Result sret 签名" ($v3h.Contains("void pnb_t_Halve(pnb_s_Result_int32__int32_ * _ret, std::int32_t x);")) "Result 签名不对"
Assert "v3 头文件嵌套 struct 字段" ($v3h.Contains("alignas(8) pnb_s_Pair inner;")) "缺少嵌套字段"
$v3mf = Get-Content -Raw "build\native_v3_regress.abi.json"
Assert "v3 清单标记 tagged 类型" ($v3mf.Contains('"tagged":true')) "缺少 tagged 标记"
Assert "v3 清单 Option 变体表" ($v3mf.Contains('"variants"')) "缺少 variants"
if (Test-Path "build\native_v3_regress.obj") {
    Assert "v3 编译自动汇编出 .obj" $true ""
} else {
    Assert "v3 编译自动汇编出 .obj（或给出明确未汇编原因）" (($v3 -join "`n").Contains("未自动汇编")) "既没有 .obj 也没有提示原因"
}
Remove-Item -LiteralPath "build\native_v3_regress.asm","build\native_v3_regress.h","build\native_v3_regress.abi.json","build\native_v3_regress.obj" -ErrorAction SilentlyContinue

Write-Host "== 原生 x64 后端（字符串/集合 + 协程） =="
$str = Run-Case "build native_str" @("build", "examples\native_str.pnb", "--backend", "native", "-o", "build\native_str_regress.asm") 0 @("导出 17 个 C ABI 符号", "penumbra-native-abi-v3") $null
$strasm = Get-Content -Raw "build\native_str_regress.asm"
Assert "字符串 .asm 调串接" ($strasm.Contains("call pnb_rt_wstr_concat")) "缺少 wstr_concat"
Assert "集合 .asm 建 List" ($strasm.Contains("call pnb_rt_list_new")) "缺少 list_new"
Assert "字符串产物带 .rt.c" (Test-Path "build\native_str_regress.rt.c") "缺少 .rt.c"
$async = Run-Case "build native_async" @("build", "examples\native_async.pnb", "--backend", "native", "-o", "build\native_async_regress.asm") 0 @("导出 8 个 C ABI 符号", "penumbra-native-abi-v3") $null
$nasync = Get-Content -Raw "build\native_async_regress.asm"
Assert "协程 .asm 有任务入口" ($nasync.Contains("pnb_demo_nasync_Tick__start PROC")) "缺少 __start 入口"
Assert "协程 .asm 派生任务" ($nasync.Contains("call pnb_rt_task_spawn")) "缺少 task_spawn"
Assert "协程 .asm 等待任务" ($nasync.Contains("call pnb_rt_task_await")) "缺少 task_await"
$com = Run-Case "build native_com" @("build", "examples\native_com.pnb", "--backend", "native", "-o", "build\native_com_regress.asm") 0 @("导出 6 个 C ABI 符号", "penumbra-native-abi-v3") $null
$ncom = Get-Content -Raw "build\native_com_regress.asm"
Assert "COM .asm 初始化" ($ncom.Contains("call pnb_com_initialize")) "缺少 com_initialize"
Assert "COM .asm 建对象" ($ncom.Contains("call pnb_com_create")) "缺少 com_create"
Assert "COM .asm 四参调用" ($ncom.Contains("call pnb_com_invoke4")) "缺少 com_invoke4"
Assert "COM 产物带 .com.c" (Test-Path "build\native_com_regress.com.c") "缺少 .com.c"
Assert "COM .com.c 注册类厂" ((Get-Content -Raw "build\native_com_regress.com.c").Contains("CoRegisterClassObject")) "缺少类厂注册"
$grd = Run-Case "build native_guard" @("build", "examples\native_guard.pnb", "--backend", "native", "-o", "build\native_guard_regress.asm") 0 @("导出 6 个 C ABI 符号", "penumbra-native-abi-v3") $null
$ngrd = Get-Content -Raw "build\native_guard_regress.asm"
Assert "guard .asm 登记 SEH 帧" ($ngrd.Contains("call pnb_seh_push")) "缺少 seh_push"
Assert "guard .asm 弹帧" ($ngrd.Contains("call pnb_seh_pop")) "缺少 seh_pop"
Assert "guard .asm 抛故障" ($ngrd.Contains("call pnb_seh_raise")) "缺少 seh_raise"
Assert "guard 产物带 .rt.c" (Test-Path "build\native_guard_regress.rt.c") "缺少 .rt.c"
Assert "guard .rt.c 装向量处理器" ((Get-Content -Raw "build\native_guard_regress.rt.c").Contains("AddVectoredExceptionHandler")) "缺少 VEH"
Remove-Item -LiteralPath "build\native_str_regress.asm","build\native_str_regress.h","build\native_str_regress.abi.json","build\native_str_regress.obj","build\native_str_regress.rt.c","build\native_async_regress.asm","build\native_async_regress.h","build\native_async_regress.abi.json","build\native_async_regress.obj","build\native_async_regress.rt.c","build\native_com_regress.asm","build\native_com_regress.h","build\native_com_regress.abi.json","build\native_com_regress.obj","build\native_com_regress.com.c","build\native_guard_regress.asm","build\native_guard_regress.h","build\native_guard_regress.abi.json","build\native_guard_regress.obj","build\native_guard_regress.rt.c" -ErrorAction SilentlyContinue


Write-Host ""
if ($ErrorCode -eq 0) {
    Write-Host "全部通过" -ForegroundColor Green
} else {
    Write-Host ("失败用例: {0}" -f ($Fail -join ", ")) -ForegroundColor Red
}
exit $ErrorCode














