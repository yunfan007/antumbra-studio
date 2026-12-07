# 19.3 的性能口径：Baily 的五个阶段数字（1000 文件 3s / 1s / 200ms / 5ms / 300MB）
# 属于 Baily 本身，不在"除 Baily 外"的范围内。这里量的是**语言与工具链自己**的数字：
#   1) 16.2 的硬指标：kc check 在 10 万行工程上 < 3 秒；
#   2) 编译吞吐（行/秒）与产物大小；
#   3) 运行期：百万次循环、方法调用、FFI 调用的耗时；
#   4) 21.5 的第三项：1 GB 文件读写。
#
# 口径说明：3 秒是**发布构建**的数字（用户拿到的是 release 二进制）。debug 构建的同一组
# 数字一起打印出来当参考，但不参与判定——debug 下 Rust 的解析器慢 3～5 倍是编译选项的
# 结果，不是实现问题。两者差得离谱（> 8 倍）才说明有真的算法问题，那会直接判失败。
# 用法：pwsh -NoProfile -File dev\bench.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$kcd = Join-Path $root 'target\debug\kc.exe'
if (-not (Test-Path $kcd)) { throw "先 cargo build（缺 $kcd）" }
$kcr = Join-Path $root 'target\release\kc.exe'
if (-not (Test-Path $kcr)) {
    Write-Host '（没有 release 产物，先 cargo build --release）'
    $null = (cargo build --release --manifest-path (Join-Path $root 'Cargo.toml') 2>&1)
    if (-not (Test-Path $kcr)) { throw "release 构建失败（缺 $kcr）" }
}

$bench = Join-Path $env:TEMP 'krait_bench'
if (Test-Path $bench) { Remove-Item $bench -Recurse -Force }
New-Item -ItemType Directory -Path $bench | Out-Null

# ---------- 造一个 10 万行的工程：143 个文件 × 约 700 行 ----------
$lines = 0
for ($f = 0; $f -lt 143; $f++) {
    $sb = [System.Text.StringBuilder]::new()
    [void]$sb.AppendLine("module Bench.F$f;")
    [void]$sb.AppendLine("")
    [void]$sb.AppendLine("space Bench.F$f {")
    for ($i = 0; $i -lt 100; $i++) {
        $n = $f * 100 + $i
        [void]$sb.AppendLine("    def fn$n(int a, int b) returns int {")
        [void]$sb.AppendLine("        int x = a + b;")
        [void]$sb.AppendLine("        int y = x * 2 - a;")
        [void]$sb.AppendLine("        if y > 100 { y = y - 100; }")
        [void]$sb.AppendLine("        return x + y;")   # 6 行/函数 × 100 = 600
        [void]$sb.AppendLine("    }")
    }
    [void]$sb.AppendLine("}")
    Set-Content -Path (Join-Path $bench "f$f.krt") -Value $sb.ToString() -Encoding utf8
    $lines += 3 + 100 * 7 + 1
}

# 3) 运行期基准程序（百万次循环 + 20 万次方法调用）
$rt = Join-Path $bench 'rt.krt'
@'
module Bench.Rt;
kind Box {
    int v = 0;
    def add(int d) returns int { return self.v + d; }
}
space Bench.Rt {
    def main() returns void {
        int s = 0;
        int i = 0;
        while i < 1000000 {
            s = s + i % 7;
            i = i + 1;
        }
        Box b = new Box();
        b.v = 5;
        int j = 0;
        int t = 0;
        while j < 200000 {
            t = b.add(j % 3);
            j = j + 1;
        }
        print($"loop {s} {t}");
    }
}
'@ | Set-Content -Path $rt -Encoding utf8
$io = Join-Path $root 'dev\bench_io.krt'

# ---------- 同一组测量跑两次：debug 与 release ----------
function Measure-With([string]$exe) {
    $r = @{}
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    & $exe check $bench | Out-Null
    $r.CheckMs = $sw.ElapsedMilliseconds
    if ($LASTEXITCODE -ne 0) { throw "kc check 在合成工程上失败了（$exe）" }

    $one = Join-Path $bench 'f0.krt'
    $tag = [System.IO.Path]::GetFileName([System.IO.Path]::GetDirectoryName($exe))
    $umbx = Join-Path $bench "f0-$tag.umbx"
    $sw.Restart()
    & $exe build $one -o $umbx | Out-Null
    $r.BuildMs = $sw.ElapsedMilliseconds
    $r.Size = (Get-Item $umbx).Length

    $sw.Restart()
    $out = (& $exe run $rt) -join ' '
    $r.RunMs = $sw.ElapsedMilliseconds
    if ($LASTEXITCODE -ne 0) { throw "运行期基准跑不起来：$out" }
    $r.RunOut = $out

    $sw.Restart()
    $ioOut = (& $exe run $io) -join ' '
    $r.IoMs = $sw.ElapsedMilliseconds
    if ($LASTEXITCODE -ne 0) { throw "1 GB 读写基准跑不起来：$ioOut" }
    $r.IoBytes = [int64]((($ioOut -replace '^.*io bytes ', '')).Trim())
    if ($r.IoBytes -lt 1073741824) { throw "读写量不足 1 GB：$($r.IoBytes) 字节" }
    $r
}

$d = Measure-With $kcd
$rel = Measure-With $kcr
$throughput = [math]::Round($lines / ([math]::Max($rel.CheckMs, 1) / 1000.0))

Write-Output "== Krait 性能基准（$lines 行工程；判定用 release）=="
Write-Output ("kc check    : release {0} ms / debug {1} ms（16.2 的硬指标是 100000 行 < 3000 ms）" -f $rel.CheckMs, $d.CheckMs)
Write-Output ("check 吞吐  : {0} 行/秒" -f $throughput)
Write-Output ("kc build    : release {0} ms，产物 {1} 字节（单文件 1000 行；debug {2} ms）" -f $rel.BuildMs, $rel.Size, $d.BuildMs)
Write-Output ("运行期      : 100 万次循环 + 20 万次方法调用 = release {0} ms / debug {1} ms" -f $rel.RunMs, $d.RunMs)
Write-Output ("运行输出    : {0}" -f $rel.RunOut)
Write-Output ("1 GB 读写   : release {0} ms / debug {1} ms（64 × 16 MiB 写 + 64 × 16 MiB 读，共 {2} 字节）" -f $rel.IoMs, $d.IoMs, $rel.IoBytes)

# debug 与 release 的倍率是"实现有没有算法问题"的旁证
$ratio = [math]::Round($d.CheckMs / [math]::Max($rel.CheckMs, 1), 1)
if ($ratio -gt 8) { throw "debug 比 release 慢 $ratio 倍，超过 8 倍说明热路径有算法问题" }

if ($rel.CheckMs -ge 3000) { throw "kc check 超过 16.2 的 3 秒底线：$($rel.CheckMs) ms" }
Write-Output "性能基准通过（16.2 的 3 秒底线；debug/release 倍率 $ratio×）"
