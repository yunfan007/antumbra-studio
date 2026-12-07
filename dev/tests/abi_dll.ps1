# C ABI 回归：把运行库 + 整图打成自包含 DLL，宿主 LoadLibrary 后按名字调函数。
# 用法：pwsh -NoProfile -File dev\tests\abi_dll.ps1 [-Root <仓库根>]
param(
    [string]$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
)

$ErrorActionPreference = 'Stop'
Set-Location $Root

$pnb = Join-Path $Root 'target\debug\pnb.exe'
if (-not (Test-Path $pnb)) { throw "先构建 pnb.exe：cargo build --bin pnb（缺 $pnb）" }
$runtime = Join-Path $Root 'target\debug\pnb_runtime.dll'
if (-not (Test-Path $runtime)) { throw "先构建运行库：cargo build --lib（缺 $runtime）" }

$work = Join-Path ([System.IO.Path]::GetTempPath()) ("pnb-abi-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $work | Out-Null
try {
    $source = Join-Path $work 'sample.pnb'
    @'
namespace abi.sample;

fn add(left: int32, right: int32) -> int32 {
    left + right
}

fn clamp(value: int32) -> int32 {
    if (value < 0) { return 0; }
    if (value > 100) { return 100; }
    return value;
}

fn Main() -> Result<(), WinError> {
    Ok(())
}
'@ | Set-Content $source -Encoding utf8

    $image = Join-Path $work 'sample.pnbx'
    & $pnb build $source -o $image | Out-Null
    if (-not (Test-Path $image)) { throw '构建整图失败' }

    $library = Join-Path $work 'sample.dll'
    & $pnb pack --image $image -o $library | Out-Null
    if (-not (Test-Path $library)) { throw '打包自包含 DLL 失败' }

    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
[StructLayout(LayoutKind.Sequential)]
public struct PnbValue { public uint kind; public uint length; public ulong bits; }
public static class PnbAbiHost {
    [DllImport("kernel32", SetLastError=true, CharSet=CharSet.Unicode)]
    public static extern IntPtr LoadLibraryW(string path);
    [DllImport("kernel32", SetLastError=true, CharSet=CharSet.Ansi)]
    public static extern IntPtr GetProcAddress(IntPtr module, string name);
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)] public delegate IntPtr SelfFn();
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)] public delegate uint CountFn(IntPtr machine);
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)] public delegate int CallFn(IntPtr machine, string function, uint argc, PnbValue[] argv, out PnbValue result);
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)] public delegate void FreeFn(IntPtr machine);
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)] public delegate IntPtr ErrorFn();
}
"@

    function Get-AbiExport {
        param([IntPtr]$Module, [string]$Name, [Type]$Type)
        $address = [PnbAbiHost]::GetProcAddress($Module, $Name)
        if ($address -eq [IntPtr]::Zero) { throw "缺少导出 $Name" }
        [Runtime.InteropServices.Marshal]::GetDelegateForFunctionPointer($address, $Type)
    }

    $module = [PnbAbiHost]::LoadLibraryW($library)
    if ($module -eq [IntPtr]::Zero) { throw "LoadLibrary 失败：$([Runtime.InteropServices.Marshal]::GetLastWin32Error())" }

    $loadSelf = Get-AbiExport $module 'pnb_vm_load_self' ([PnbAbiHost+SelfFn])
    $callFunction = Get-AbiExport $module 'pnb_vm_call' ([PnbAbiHost+CallFn])
    $countFunctions = Get-AbiExport $module 'pnb_vm_function_count' ([PnbAbiHost+CountFn])
    $freeMachine = Get-AbiExport $module 'pnb_vm_free' ([PnbAbiHost+FreeFn])
    $readError = Get-AbiExport $module 'pnb_last_error' ([PnbAbiHost+ErrorFn])

    $machine = $loadSelf.Invoke()
    if ($machine -eq [IntPtr]::Zero) {
        $reason = [Runtime.InteropServices.Marshal]::PtrToStringUTF8($readError.Invoke())
        throw "pnb_vm_load_self 取不到自带整图：$reason"
    }
    try {
        $total = $countFunctions.Invoke($machine)
        if ($total -lt 3) { throw "导出函数太少：$total" }

        $operands = New-Object 'PnbValue[]' 2
        $operands[0] = [PnbValue]@{ kind = 1; length = 0; bits = 2 }
        $operands[1] = [PnbValue]@{ kind = 1; length = 0; bits = 3 }
        $sum = New-Object PnbValue
        $code = $callFunction.Invoke($machine, 'add', 2, $operands, [ref]$sum)
        if ($code -ne 0) {
            $reason = [Runtime.InteropServices.Marshal]::PtrToStringUTF8($readError.Invoke())
            throw "调用 add 失败，返回码 $code：$reason"
        }
        if ($sum.bits -ne 5) { throw "add(2,3) 应为 5，实际 $($sum.bits)" }

        $single = New-Object 'PnbValue[]' 1
        $single[0] = [PnbValue]@{ kind = 1; length = 0; bits = 250 }
        $clamped = New-Object PnbValue
        $code = $callFunction.Invoke($machine, 'clamp', 1, $single, [ref]$clamped)
        if ($code -ne 0) { throw "调用 clamp 失败，返回码 $code" }
        if ($clamped.bits -ne 100) { throw "clamp(250) 应为 100，实际 $($clamped.bits)" }
    }
    finally {
        $freeMachine.Invoke($machine)
    }
    Write-Host 'C ABI 通过：自包含 DLL 能自查整图并按名字调函数'
}
finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
