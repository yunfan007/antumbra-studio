# Krait C ABI（程序形态）：`kc cabi` 产出普通 DLL，宿主按函数名直调；执行仍在 VM。
# 用法：pwsh -NoProfile -File dev\tests\cabi_program.ps1
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
Set-Location $root

$kc = Join-Path $root 'target\debug\kc.exe'
if (-not (Test-Path $kc)) { throw "先构建 kc.exe：cargo build --bin kc（缺 $kc）" }
$runtime = Join-Path $root 'target\debug\krait.dll'
if (-not (Test-Path $runtime)) { throw "先构建运行库：cargo build --lib（缺 $runtime）" }

$work = Join-Path ([System.IO.Path]::GetTempPath()) ("krait-cabi-" + [guid]::NewGuid().ToString('N'))
$src = Join-Path $work 'src'
New-Item -ItemType Directory -Force $src | Out-Null
try {
    @'
module Demo;

space Demo {
    pub def add(int left, int right) returns int {
        return left + right;
    }

    pub def clamp250(int value) returns int {
        if value > 250 {
            return 250;
        }
        return value;
    }

    pub def label() returns str {
        return "krait cabi ok";
    }

    pub def echo_text(str text) returns str {
        return text;
    }

    def main() returns void {
        print("krait cabi demo");
    }
}
'@ | Set-Content (Join-Path $src 'main.krt') -Encoding utf8
    @'
{
  "name": "demo",
  "src": "src",
  "outDir": "out",
  "abi": "c",
  "opt": 0,
  "deps": [],
  "testEntry": ""
}
'@ | Set-Content (Join-Path $work 'demo.kproj') -Encoding utf8

    $out = Join-Path $work 'out'
    $log = (& $kc cabi (Join-Path $work 'demo.kproj') -o $out 2>&1) -join "`n"
    if ($LASTEXITCODE -ne 0) { throw "kc cabi 失败：$log" }
    $dll = Join-Path $out 'demo.dll'
    $header = Join-Path $out 'demo.h'
    if (-not (Test-Path $dll)) { throw "没有产出 $dll" }
    if (-not (Test-Path $header)) { throw "没有产出 $header" }
    if (-not (Test-Path (Join-Path $out 'krait_runtime.dll'))) { throw '没有把 krait_runtime.dll 放到产物目录' }

    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class KraitCabiHost {
    const string Dll = @"$dll";
    [DllImport(Dll)] public static extern int krait_cabi_load();
    [DllImport(Dll)] public static extern IntPtr krait_cabi_error();
    [DllImport(Dll)] public static extern void krait_cabi_free_str(IntPtr text);
    [DllImport(Dll)] public static extern long add(long left, long right);
    [DllImport(Dll)] public static extern long clamp250(long value);
    [DllImport(Dll)] public static extern IntPtr label();
    [DllImport(Dll)] public static extern IntPtr echo_text(string text);
}
"@

    $code = [KraitCabiHost]::krait_cabi_load()
    if ($code -ne 0) {
        throw ("初始化失败 rc=$code：" + [Runtime.InteropServices.Marshal]::PtrToStringAnsi([KraitCabiHost]::krait_cabi_error()))
    }
    $sum = [KraitCabiHost]::add(2, 3)
    if ($sum -ne 5) { throw "add(2,3) 返回 $sum，期望 5" }
    $clamped = [KraitCabiHost]::clamp250(999)
    if ($clamped -ne 250) { throw "clamp250(999) 返回 $clamped，期望 250" }

    $text = $null
    $p = [KraitCabiHost]::label()
    if ($p -ne [IntPtr]::Zero) {
        $text = [Runtime.InteropServices.Marshal]::PtrToStringAnsi($p)
        [KraitCabiHost]::krait_cabi_free_str($p)
    }
    if ($text -ne 'krait cabi ok') { throw "label() 返回 '$text'，期望 'krait cabi ok'" }

    $echoed = $null
    $q = [KraitCabiHost]::echo_text('hello krait')
    if ($q -ne [IntPtr]::Zero) {
        $echoed = [Runtime.InteropServices.Marshal]::PtrToStringAnsi($q)
        [KraitCabiHost]::krait_cabi_free_str($q)
    }
    if ($echoed -ne 'hello krait') { throw "echo_text 返回 '$echoed'，期望 'hello krait'" }

    "add=$sum clamp=$clamped label=$text echo=$echoed"
    'C ABI 程序通过'
}
finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
