# 根集完整性回归：裁决的"活引用"判据必须把所有持有者都算成根。
#
# 这不是泄漏测试，是**正确性**测试：漏一个根，裁决就会把活对象当垃圾拆掉，
# 之后读它拿到的是死槽（Unit），表现为"操作数类型不适用"之类完全不相干的报错。
# 三个用例分别压三类容易漏的根：
#   1. 挂起任务的帧：环只在 Hold 的参数里，主任务在 await（不在 self.frames 上）；
#   2. 已完成任务的结果：环只由 TaskRec.result 持有，调用方还没 await；
#   3. 两层任务：内层挂起时环只在内层帧里，外层也在等。
$ErrorActionPreference = "Stop"
$pnb = Join-Path $PSScriptRoot "..\..\target\debug\pnb.exe"
if (-not (Test-Path -LiteralPath $pnb)) {
    throw "找不到 $pnb，请先 cargo build --bin pnb"
}

$tmp = Join-Path $env:TEMP ("pnb_roots_" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tmp | Out-Null

$cases = @()

# ---------------------------------------------------------------- 1 挂起任务
$cases += @{
    Name = "suspended"
    Src = @'
namespace roots.test;
using System.Console as con;
[local] struct Node { next: Option<Node>, v: int32, }
async fn Spin(n: int32) -> int32 {
    let i: int32 = 0;
    while i < n { i = i + 1; }
    return i;
}
async fn Hold(x: Node) -> int32 {
    let k: int32 = await Spin(90000);
    let v: int32 = x.v;
    return v + k;
}
int32 Main() {
    let a: Node = Node { next = None, v = 11 };
    let b: Node = Node { next = None, v = 22 };
    let oa: Option<Node> = Some(a);
    let ob: Option<Node> = Some(b);
    a.next = ob;
    b.next = oa;
    let t: Task<int32> = Hold(a);
    let got: int32 = await t;
    con.WriteLineInt(got);
    con.WriteLineInt(a.v);
    con.WriteLineInt(b.v);
    return 0;
}
'@
    Expect = @("90011", "11", "22")
}

# ---------------------------------------------------------------- 2 已完成任务的结果
$cases += @{
    Name = "result"
    Src = @'
namespace roots.test;
using System.Console as con;
[local] struct Node { next: Option<Node>, v: int32, w: int32, }
async fn Spin(n: int32) -> int32 {
    let i: int32 = 0;
    while i < n { i = i + 1; }
    return i;
}
async fn Make(v: int32) -> Node {
    let a: Node = Node { next = None, v = v, w = v + 1 };
    let b: Node = Node { next = None, v = v + 1, w = v + 2 };
    let oa: Option<Node> = Some(a);
    let ob: Option<Node> = Some(b);
    a.next = ob;
    b.next = oa;
    let k: int32 = await Spin(60000);
    return a;
}
int32 Main() {
    let t: Task<Node> = Make(30);
    let k: int32 = await Spin(90000);
    let n: Node = await t;
    con.WriteLineInt(n.v + k);
    con.WriteLineInt(n.w);
    return 0;
}
'@
    Expect = @("90030", "31")
}

# ---------------------------------------------------------------- 3 两层任务
$cases += @{
    Name = "nested"
    Src = @'
namespace roots.test;
using System.Console as con;
[local] struct Node { next: Option<Node>, v: int32, }
async fn Spin(n: int32) -> int32 {
    let i: int32 = 0;
    while i < n { i = i + 1; }
    return i;
}
async fn Inner(x: Node) -> int32 {
    let k: int32 = await Spin(70000);
    return x.v + k;
}
async fn Outer(x: Node) -> int32 {
    let got: int32 = await Inner(x);
    return got + 1;
}
int32 Main() {
    let a: Node = Node { next = None, v = 7 };
    let b: Node = Node { next = None, v = 8 };
    let oa: Option<Node> = Some(a);
    let ob: Option<Node> = Some(b);
    a.next = ob;
    b.next = oa;
    let t: Task<int32> = Outer(a);
    let got: int32 = await t;
    con.WriteLineInt(got);
    con.WriteLineInt(b.v);
    return 0;
}
'@
    Expect = @("70008", "8")
}

# ---------------------------------------------------------------- 4 环里的 deinit 看得见字段
# 载荷（字段）一旦被 detach，析构就读不到自己的字段。环核释放必须先跑 deinit、
# 再摘载荷；这条用例就是钉住那个顺序的。
$cases += @{
    Name = "deinit_fields"
    Src = @'
namespace roots.test;
using System.Console as con;
[local] struct Node {
    next: Option<Node>,
    v: int32,
    deinit {
        con.WriteLineInt(self.v);
    }
}
void Build() {
    let a: Node = Node { next = None, v = 71 };
    let b: Node = Node { next = None, v = 72 };
    let oa: Option<Node> = Some(a);
    let ob: Option<Node> = Some(b);
    a.next = move ob;
    b.next = move oa;
}
int32 Main() {
    Build();
    return 0;
}
'@
    Expect = @("71", "72")
}

$failed = 0
foreach ($c in $cases) {
    $file = Join-Path $tmp ($c.Name + ".pnb")
    [System.IO.File]::WriteAllText($file, $c.Src, [System.Text.UTF8Encoding]::new($false))
    $out = & $pnb run $file 2>&1
    $lines = @($out | ForEach-Object { "$_".Trim() } | Where-Object { $_ -ne "" -and $_ -notmatch '^结果 ' })
    $ok = ($lines.Count -eq $c.Expect.Count)
    if ($ok) {
        for ($i = 0; $i -lt $lines.Count; $i++) {
            if ($lines[$i] -ne $c.Expect[$i]) { $ok = $false; break }
        }
    }
    if ($ok) {
        "  [OK]   $($c.Name)：$($lines -join ' / ')"
    } else {
        $failed++
        "  [FAIL] $($c.Name)：期望 $($c.Expect -join ' / ')，实际 $($lines -join ' / ')"
        $out | Select-Object -First 6 | ForEach-Object { "         | $_" }
    }
}

Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
if ($failed -ne 0) {
    "根集回归：$failed 项失败（含编译错误）"
    exit 1
}
"根集回归：全部通过（$($cases.Count) 项）"
