# 构建 Antumbra Studio 1.0.0 单文件安装包。
#
# 做三件事：编出安装器骨架 → 把发行所需文件摆进 stage → 把 stage 贴到骨架尾部。
# 产物：.release\dist\AntumbraStudio-1.0.0-Setup.exe
#
# 用法（在仓库根）：
#   pwsh -File installer\build.ps1
#   pwsh -File installer\build.ps1 -SkipCargoBuild       已有 pnb.exe 时跳过主程序编译
#   pwsh -File installer\build.ps1 -Tree <发行树> -DocsDir <文档目录> -BinDir <bin 目录>
#
# 默认值：-Tree 取仓库根；-BinDir 取 target\release；-DocsDir 取 -Tree 下的 docs。

param(
    [switch]$SkipCargoBuild,
    [string]$Version = '1.0.0',
    [string]$Tree = '',
    [string]$DocsDir = '',
    [string]$BinDir = ''
)

$ErrorActionPreference = 'Stop'

$installerDir = $PSScriptRoot
$root = (Resolve-Path (Join-Path $installerDir '..')).Path

if (-not $Tree) { $Tree = $root }
$Tree = (Resolve-Path -LiteralPath $Tree).Path

if (-not $BinDir) {
    $candidates = @(
        (Join-Path $root 'target\release'),
        (Join-Path $root '.release\target\release')
    )
    $BinDir = $candidates | Where-Object { Test-Path -LiteralPath (Join-Path $_ 'pnb.exe') } | Select-Object -First 1
    if (-not $BinDir) { $BinDir = $candidates[0] }
}

if (-not $DocsDir) { $DocsDir = Join-Path $Tree 'docs' }

$release = Join-Path $root '.release'
$stage = Join-Path $release 'stage'
$dist = Join-Path $release 'dist'
$setupName = "AntumbraStudio-$Version-Setup.exe"

function Step([string]$msg) { Write-Host ""; Write-Host "== $msg" -ForegroundColor Cyan }

Step "1/4 编译 Penumbra 主程序"
if ($SkipCargoBuild) {
    Write-Host "跳过（-SkipCargoBuild）"
} else {
    Push-Location $Tree
    $env:CARGO_TARGET_DIR = (Join-Path $release 'ctarget')
    cargo build --release
    $code = $LASTEXITCODE
    Remove-Item Env:\CARGO_TARGET_DIR
    Pop-Location
    if ($code -ne 0) { throw "cargo build 失败" }
    $BinDir = Join-Path $release 'ctarget\release'
}

$pnb = Join-Path $BinDir 'pnb.exe'
$ide = Join-Path $BinDir 'antumbra.exe'
foreach ($f in $pnb, $ide) {
    if (-not (Test-Path -LiteralPath $f)) { throw "缺少 $f，先编译主程序（去掉 -SkipCargoBuild）" }
}

# Krait 编译器：IDE 打开 .kproj 时要找得到 kc.exe，装完不能只有 Penumbra 能用。
Step "1.5/4 编译 Krait 编译器"
$kraitDir = Join-Path $Tree 'krait'
$kc = $null
$molt = $null
if (Test-Path -LiteralPath (Join-Path $kraitDir 'Cargo.toml')) {
    if ($SkipCargoBuild) {
        $candidate = Join-Path $kraitDir 'target\release\kc.exe'
        if (Test-Path -LiteralPath $candidate) {
            $kc = $candidate
            $moltCandidate = Join-Path $kraitDir 'target\release\molt.exe'
            if (Test-Path -LiteralPath $moltCandidate) { $molt = $moltCandidate }
            Write-Host "跳过（-SkipCargoBuild），复用 $candidate"
        } else {
            throw "缺少 $candidate，先编译 Krait（cd krait; cargo build --release）"
        }
    } else {
        Push-Location $kraitDir
        cargo build --release
        $code = $LASTEXITCODE
        Pop-Location
        if ($code -ne 0) { throw "Krait cargo build 失败" }
        $kc = Join-Path $kraitDir 'target\release\kc.exe'
        if (-not (Test-Path -LiteralPath $kc)) { throw "缺少 $kc" }
        $moltCandidate = Join-Path $kraitDir 'target\release\molt.exe'
        if (Test-Path -LiteralPath $moltCandidate) { $molt = $moltCandidate }
    }
} else {
    Write-Host "发行树里没有 krait/，跳过（安装包将不含 Krait 支持）" -ForegroundColor Yellow
}

Step "2/4 编译安装器骨架"
Push-Location $installerDir
cargo build --release
$code = $LASTEXITCODE
Pop-Location
if ($code -ne 0) { throw "安装器编译失败" }

$stub = Join-Path $installerDir 'target\release\penumbra-setup.exe'
if (-not (Test-Path -LiteralPath $stub)) { throw "缺少安装器骨架：$stub" }

Step "3/4 摆 stage"
if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
New-Item -ItemType Directory -Path $stage -Force | Out-Null

$binStage = Join-Path $stage 'bin'
$docStage = Join-Path $stage 'docs'
New-Item -ItemType Directory -Path $binStage, $docStage -Force | Out-Null

Copy-Item -LiteralPath $pnb, $ide -Destination $binStage
if ($kc) {
    Copy-Item -LiteralPath $kc -Destination $binStage
}
if ($molt) {
    Copy-Item -LiteralPath $molt -Destination $binStage
}
Copy-Item -LiteralPath (Join-Path $installerDir 'scripts\post-install.ps1') -Destination $stage
Copy-Item -LiteralPath (Join-Path $installerDir 'scripts\uninstall.ps1') -Destination $stage

# 文档目录搬过家（老发行树是 语言规范\*.pdf、教程\*.pdf，现仓库是 docs\ 平铺），
# 按候选名逐个找，找到几份装几份；一份都没有才算失败。
$docCandidates = @(
    'Penumbra-语言规范-v1.0.pdf',
    'Penumbra-语言规范-v1.0.docx',
    'Krait-语言规范-v0.1-预览.pdf',
    '教程.md',
    '教程.pdf',
    # 教程与 README 会引用这几份，装了才不会指向不存在的文件
    '语法参考.md',
    'BCL参考.md',
    '项目文件.md',
    '窗体设计器.md',
    'VERDICT-内存管理理论.md',
    'IDE-命令总线.md'
)
$docCount = 0
foreach ($name in $docCandidates) {
    $f = Join-Path $DocsDir $name
    if (Test-Path -LiteralPath $f) {
        Copy-Item -LiteralPath $f -Destination $docStage
        $docCount++
    }
}
if ($docCount -eq 0) { throw "文档目录 $DocsDir 里既没有语言规范也没有教程" }

# 偏差清单等"规范符合性"文档在 docs\reference 下，教程附录 B 直接引用它们。
# 只发面向读者的那几份：开发过程记录（进度、收官、审计、目录清理）属于工作台账，不进安装包。
$refDocs = Join-Path $DocsDir 'reference'
if (Test-Path -LiteralPath $refDocs) {
    Copy-Item -LiteralPath $refDocs -Destination $docStage -Recurse
    $refStage = Join-Path $docStage 'reference'
    foreach ($name in '规范对齐审计.md', '外部目录清理-2026-12-05.md', 'A3-A10-收官记录-2026-12-05.md', 'Krait-进度-2026-12-06.md') {
        $stale = Join-Path $refStage $name
        if (Test-Path -LiteralPath $stale) { Remove-Item -LiteralPath $stale -Force }
    }
}

Copy-Item -LiteralPath (Join-Path $Tree 'README.md') -Destination $stage
$license = Join-Path $Tree 'LICENSE'
if (-not (Test-Path -LiteralPath $license)) { $license = Join-Path $root 'LICENSE' }
if (Test-Path -LiteralPath $license) {
    Copy-Item -LiteralPath $license -Destination $stage
} else {
    Write-Host "找不到 LICENSE，安装包将不含许可证" -ForegroundColor Yellow
}

# 示例目录在仓库里搬过家：老发行树在根上，现仓库在 dev\examples，两处都认。
$examplesSrc = Join-Path $Tree 'examples'
if (-not (Test-Path -LiteralPath $examplesSrc)) {
    $examplesSrc = Join-Path $Tree 'dev\examples'
}
if (Test-Path -LiteralPath $examplesSrc) {
    Copy-Item -LiteralPath $examplesSrc -Destination $stage -Recurse
    if ((Split-Path -Leaf $examplesSrc) -ne 'examples') {
        Rename-Item -LiteralPath (Join-Path $stage (Split-Path -Leaf $examplesSrc)) -NewName 'examples'
    }
} else {
    Write-Host "找不到示例目录，安装包将不含示例" -ForegroundColor Yellow
}

# 示例里的构建产物不该进安装包
Get-ChildItem -LiteralPath (Join-Path $stage 'examples') -Recurse -File -Include *.exe, *.pnbo, *.pnbx, *.pnbg |
    Remove-Item -Force

# Krait 示例：runnable 下 5 个能直接跑的样例，spec 下是可执行语言用例。
# 只搬用例，不搬门禁脚本与夹具工程。
$kraitExamples = Join-Path $Tree 'krait\dev\examples\runnable'
if (Test-Path -LiteralPath $kraitExamples) {
    $kraitStage = Join-Path $stage 'examples\krait'
    New-Item -ItemType Directory -Path $kraitStage -Force | Out-Null
    Copy-Item -LiteralPath $kraitExamples -Destination (Join-Path $kraitStage 'runnable') -Recurse
    $kraitSpec = Join-Path $Tree 'krait\dev\spec\run'
    if (Test-Path -LiteralPath $kraitSpec) {
        Copy-Item -LiteralPath $kraitSpec -Destination (Join-Path $kraitStage 'spec') -Recurse
    }
    Get-ChildItem -LiteralPath $kraitStage -Recurse -File -Include *.umbx, *.obj, *.dll, *.exe | Remove-Item -Force
}

$files = Get-ChildItem -LiteralPath $stage -Recurse -File
$bytes = ($files | Measure-Object -Property Length -Sum).Sum
Write-Host ("stage: {0} 个文件，{1:N1} MB" -f $files.Count, ($bytes / 1MB))

Step "4/4 打包单文件安装包"
if (-not (Test-Path -LiteralPath $dist)) { New-Item -ItemType Directory -Path $dist -Force | Out-Null }
$out = Join-Path $dist $setupName
if (Test-Path -LiteralPath $out) { Remove-Item -LiteralPath $out -Force }
& $stub --pack $stage $out
if ($LASTEXITCODE -ne 0) { throw "打包失败" }

$size = (Get-Item -LiteralPath $out).Length
Write-Host ""
Write-Host ("产物：{0}" -f $out) -ForegroundColor Green
Write-Host ("大小：{0:N1} MB" -f ($size / 1MB))
