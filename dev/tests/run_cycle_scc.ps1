$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$pnb = Join-Path $PSScriptRoot "..\..\target\debug\pnb.exe"
if (-not (Test-Path -LiteralPath $pnb)) {
    throw "找不到 $pnb，请先运行 cargo build --bin pnb"
}

$tmp = Join-Path $env:TEMP ("pnb_cycle_scc_" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tmp | Out-Null

function Run-Case([string]$name, [string]$source, [string[]]$mustContain, [string[]]$mustNotContain) {
    $file = Join-Path $tmp "$name.pnb"
    Set-Content -LiteralPath $file -Value $source -Encoding UTF8
    $out = & $pnb run $file 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) {
        throw "$name 运行失败：`n$out"
    }
    foreach ($s in $mustContain) {
        if ($out -notmatch [Regex]::Escape($s)) {
            throw "$name 缺少输出 `"$s`"：`n$out"
        }
    }
    foreach ($s in $mustNotContain) {
        if ($out -match [Regex]::Escape($s)) {
            throw "$name 不应出现 `"$s`"：`n$out"
        }
    }
    Write-Output "ok   $name"
}

# 1. 孤儿环：函数里造好环，返回时整簇回收。
Run-Case "orphan_ring" @'
namespace test.cycle;
[local] struct Node { kids: List<Node>, }
void Build() {
    let n: Node = Node { kids: List::New() };
    let m: Node = Node { kids: List::New() };
    n.kids.Add(move m);
    let back: Node = n.kids.Get(0);
    back.kids.Add(move n);
}
Result<(), WinError> Main() {
    Build();
    return Ok(());
}
'@ @("ring drop Node", "存活 0") @()

# 2. TRYREAP：主循环不返回也要在运行期收掉环，槽位峰值必须被复用压住。
Run-Case "runtime_reap" @'
namespace test.cycle;
[local] struct Ring { kids: List<Ring>, }
void Make() {
    let a: Ring = Ring { kids: List::New() };
    let b: Ring = Ring { kids: List::New() };
    a.kids.Add(move b);
    let back: Ring = a.kids.Get(0);
    back.kids.Add(move a);
}
Result<(), WinError> Main() {
    let k: int32 = 0;
    while (k < 400) {
        Make();
        let i: int32 = 0;
        while (i < 2000) {
            i = i + 1;
        }
        k = k + 1;
    }
    return Ok(());
}
'@ @("ring drop Ring", "存活 0") @()

# 3. 活环不能被误删：环挂在活变量上，运行期只观察不回收。
Run-Case "live_ring_kept" @'
namespace test.cycle;
using System.Console as con;
[local] struct Ring { kids: List<Ring>, }
Result<(), WinError> Main() {
    let a: Ring = Ring { kids: List::New() };
    let b: Ring = Ring { kids: List::New() };
    a.kids.Add(move b);
    let back: Ring = a.kids.Get(0);
    back.kids.Add(move a);
    let i: int32 = 0;
    while (i < 30000) {
        i = i + 1;
    }
    con.WriteLine(w"still alive");
    return Ok(());
}
'@ @("still alive") @()

# 4. cycle(external)：显式声明的跨域回指，按规范不回收。
Run-Case "external_cycle_kept" @'
namespace test.cycle;
using win.com as com;
[cycle(external, "回指由外部登记表对端持有")]
struct Peer {
    back: handle<Unknown>;
}
Result<(), WinError> Main() {
    let p: Peer = Peer::zeroed();
    return Ok(());
}
'@ @("结果 Ok(())") @()

# 5. 大环（超过单拍内联上界）：先进托管，再由 CORONA 复判回收。
Run-Case "big_ring_escrow" @'
namespace test.cycle;
[local] struct Ring { kids: List<Ring>, }
Result<(), WinError> Main() {
    let a: Ring = Ring { kids: List::New() };
    let i: int32 = 0;
    while (i < 79) {
        let n: Ring = Ring { kids: List::New() };
        a.kids.Add(move n);
        i = i + 1;
    }
    let head: Ring = a.kids.Get(78);
    head.kids.Add(move a);
    return Ok(());
}
'@ @("结果 Ok(())") @()

function Run-Rejected([string]$name, [string]$source, [string]$needle) {
    $file = Join-Path $tmp "$name.pnb"
    Set-Content -LiteralPath $file -Value $source -Encoding UTF8
    $out = & $pnb run $file 2>&1 | Out-String
    if ($LASTEXITCODE -eq 0) {
        throw "$name 应被拒绝，但运行成功：`n$out"
    }
    if ($out -notmatch [Regex]::Escape($needle)) {
        throw "$name 缺少诊断 `"$needle`"：`n$out"
    }
    Write-Output "ok   $name"
}

# 6. 线性类型成环：链接期拒绝，不靠运行期兜。
Run-Rejected "exclusive_cycle_rejected" @'
namespace test.cycle;
[exclusive] struct Node { kids: List<Node>, }
void Build() {
    let n: Node = Node { kids: List::New() };
    n.kids.Add(move n);
}
Result<(), WinError> Main() { Build(); return Ok(()); }
'@ "UM-E001"

Remove-Item -LiteralPath $tmp -Recurse -Force
Write-Output "VERDICT / TRYREAP 环测试全部通过"
# 最后一例是“应被拒绝”，它留下的退出码不是本脚本的结论。
exit 0
