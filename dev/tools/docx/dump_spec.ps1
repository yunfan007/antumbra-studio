# 从 docx 导出只读 Markdown 镜像（规范真源是 docx，本脚本只做导出与完整性校验）。
# 用法：pwsh -File dev\tools\docx\dump_spec.ps1 [-Docx <path>] [-Out <path>] [-Check]
# 输出：docs\规范\规范镜像.md（含章节标题、正文段落；目录域与域代码被剔除）

param(
    [string]$Docx = "docs\Penumbra-语言规范-v1.0.docx",
    [string]$Out = "docs\规范\规范镜像.md",
    [switch]$Check
)

$ErrorActionPreference = "Stop"
$repo = Resolve-Path (Join-Path $PSScriptRoot "..\..\..")
$docxPath = Join-Path $repo $Docx
$outPath = Join-Path $repo $Out
$docxLabel = $Docx
if (-not (Test-Path -LiteralPath $docxPath)) {
    # 整理后规范 docx 与源码同级放在 ..\文档，按文件名回退查找。
    $siblingDoc = Join-Path (Join-Path (Split-Path -Parent $repo.Path) '文档') (Split-Path -Leaf $Docx)
    if (Test-Path -LiteralPath $siblingDoc) {
        $docxPath = $siblingDoc
        $docxLabel = '..\文档\' + (Split-Path -Leaf $Docx)
    }
}
if (-not (Test-Path -LiteralPath $docxPath)) { throw "找不到 $docxPath" }

Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [System.IO.Compression.ZipFile]::OpenRead($docxPath)
try {
    $entry = $zip.Entries | Where-Object { $_.FullName -eq "word/document.xml" }
    $sr = New-Object System.IO.StreamReader($entry.Open())
    $xml = $sr.ReadToEnd()
    $sr.Close()
} finally { $zip.Dispose() }

$paras = ($xml -replace '</w:p>', "`n") -replace '<[^>]+>', ''
$paras = [System.Net.WebUtility]::HtmlDecode($paras)
$lines = $paras -split "`n" | ForEach-Object { $_.Trim() } | Where-Object {
    $_ -ne '' -and $_ -notmatch 'PAGEREF' -and $_ -notmatch '^TOC ' -and $_ -notmatch '^HYPERLINK'
}

$body = New-Object System.Collections.Generic.List[string]
foreach ($l in $lines) {
    if ($l -match '^第\s*[0-9一二三四五六七八九十]+\s*章' -or $l -match '^附录\s*[A-Z]') { $body.Add("## " + $l) }
    elseif ($l -match '^\d+\.\d+\s+\S') { $body.Add("### " + $l) }
    else { $body.Add($l) }
}

$chars = ($body -join '').Length
$stamp = Get-Date -Format "yyyy-MM-dd HH:mm:ss"
# 标题跟 docx 走：这份脚本同时给 Penumbra 与 Krait 两边导出，写死一边会误导读者
$title = if ((Split-Path $docxPath -Leaf) -match '^Krait') { 'Krait 语言规范 · Markdown 镜像' } else { 'Penumbra 语言规范 · Markdown 镜像' }
$header = @(
    "# $title",
    "",
    "> 真源：``$docxLabel``（只读镜像，禁止手改；改动请改 docx 后重跑本脚本）",
    "> 导出时间：$stamp",
    "> 统计：$($body.Count) 行 / $chars 字 / 章节 $(($body | Where-Object { $_ -like '## *' }).Count) 个",
    ""
)
$content = ($header + $body) -join "`n"

if ($Check) {
    if (-not (Test-Path -LiteralPath $outPath)) { throw "镜像不存在：$outPath" }
    $old = Get-Content -LiteralPath $outPath -Raw -Encoding UTF8
    $oldChars = ($old -replace '\s', '').Length
    $newChars = ($content -replace '\s', '').Length
    $delta = [Math]::Abs($newChars - $oldChars) / [Math]::Max(1, $newChars)
    "镜像字数 {0}，docx 导出 {1}，偏差 {2:P2}" -f $oldChars, $newChars, $delta
    if ($delta -gt 0.001) { "镜像与 docx 不一致（>0.1%），判有损" ; exit 1 }
    "镜像与 docx 一致"
    exit 0
}

New-Item -ItemType Directory -Force -Path (Split-Path -Parent $outPath) | Out-Null
$content | Set-Content -Encoding UTF8 $outPath
"已写出：{0}" -f $outPath
"行 {0} / 字 {1} / 章节 {2}" -f $body.Count, $chars, ($body | Where-Object { $_ -like '## *' }).Count
