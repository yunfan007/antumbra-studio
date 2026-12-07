# C ABI（程序形态）：`pnb cabi` 产出普通 DLL，宿主按函数名直调；执行仍在 VM。
# 用法：pwsh -NoProfile -File dev\tests\cabi_program.ps1 [-Root <仓库根>]
param(
    [string]$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
)

$ErrorActionPreference = 'Stop'
Set-Location $Root

$pnb = Join-Path $Root 'target\debug\pnb.exe'
if (-not (Test-Path $pnb)) { throw "先构建 pnb.exe：cargo build --bin pnb（缺 $pnb）" }
$runtime = Join-Path $Root 'target\debug\pnb_runtime.dll'
if (-not (Test-Path $runtime)) { throw "先构建运行库：cargo build --lib（缺 $runtime）" }

$work = Join-Path ([System.IO.Path]::GetTempPath()) ("pnb-cabi-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $work | Out-Null
try {
    $source = Join-Path $work 'demo.pnb'
    @'
namespace cabi.demo;

fn add(left: int32, right: int32) -> int32 {
    return left + right;
}

fn clamp250(value: int32) -> int32 {
    if value > 250 {
        return 250;
    }
    return value;
}

fn label() -> WStr {
    return w"cabi ok";
}

fn echo_text(text: String) -> String {
    return text;
}

fn Main() {
    let sum: int32 = add(1, 2);
}
'@ | Set-Content $source -Encoding utf8

    $out = Join-Path $work 'out'
    $log = (& $pnb cabi $source -o $out 2>&1) -join "`n"
    if ($LASTEXITCODE -ne 0) { throw "pnb cabi 失败：$log" }
    $dll = Join-Path $out 'demo.dll'
    $header = Join-Path $out 'demo.h'
    if (-not (Test-Path $dll)) { throw "没有产出 $dll" }
    if (-not (Test-Path $header)) { throw "没有产出 $header" }
    if (-not (Test-Path (Join-Path $out 'pnb_runtime.dll'))) { throw '没有把 pnb_runtime.dll 放到产物目录' }

    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class PnbCabiHost {
    const string Dll = @"$dll";
    [DllImport(Dll)] public static extern int penumbra_cabi_load();
    [DllImport(Dll)] public static extern IntPtr penumbra_cabi_error();
    [DllImport(Dll)] public static extern void penumbra_cabi_free_wstr(IntPtr text);
    [DllImport(Dll)] public static extern void penumbra_cabi_free_str(IntPtr text);
    [DllImport(Dll)] public static extern int add(int left, int right);
    [DllImport(Dll)] public static extern int clamp250(int value);
    [DllImport(Dll)] public static extern IntPtr label();
    [DllImport(Dll)] public static extern IntPtr echo_text(string text);
}
"@

    $code = [PnbCabiHost]::penumbra_cabi_load()
    if ($code -ne 0) {
        throw ("初始化失败 rc=$code：" + [Runtime.InteropServices.Marshal]::PtrToStringAnsi([PnbCabiHost]::penumbra_cabi_error()))
    }
    $sum = [PnbCabiHost]::add(2, 3)
    if ($sum -ne 5) { throw "add(2,3) 返回 $sum，期望 5" }
    $clamped = [PnbCabiHost]::clamp250(999)
    if ($clamped -ne 250) { throw "clamp250(999) 返回 $clamped，期望 250" }

    $text = $null
    $p = [PnbCabiHost]::label()
    if ($p -ne [IntPtr]::Zero) {
        $text = [Runtime.InteropServices.Marshal]::PtrToStringUni($p)
        [PnbCabiHost]::penumbra_cabi_free_wstr($p)
    }
    if ($text -ne 'cabi ok') { throw "label() 返回 '$text'，期望 'cabi ok'" }

    $echoed = $null
    $q = [PnbCabiHost]::echo_text('hello cabi')
    if ($q -ne [IntPtr]::Zero) {
        $echoed = [Runtime.InteropServices.Marshal]::PtrToStringAnsi($q)
        [PnbCabiHost]::penumbra_cabi_free_str($q)
    }
    if ($echoed -ne 'hello cabi') { throw "echo_text 返回 '$echoed'，期望 'hello cabi'" }

    "add=$sum clamp=$clamped label=$text echo=$echoed"
    'C ABI 程序通过'
}
finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
