# 定点改 docx 段落：按“段落纯文本包含某段独特文字”定位。
# 用法：
#   -Find "独特片段" -Text "整段新文字"          整段替换
#   -InsertAfter "独特片段" -Append @("段1","段2") 在某段之后插入段落
#   -Append @(...) [-HeadingFrom "17.10"]        追加到文末（可给标题模板）
#   -Append 的每项可用 "H|标题文字" 表示用标题模板（需 -HeadingFrom 指定一个现有标题段）
# 设计取舍：只改 word/document.xml 里的段落文本，段落属性（pPr）与首个 run 的字符属性（rPr）原样保留；
# 其余 zip 条目逐字节复制。改前自动备份到 .ops\spec\backup。
param(
    [Parameter(Mandatory = $true)][string]$Docx,
    [string]$Find,
    [string]$Text,
    [string]$InsertAfter,
    [string]$InsertBefore,
    [switch]$SkipToc,
    [string]$FindFile,
    [string]$TextFile,
    [string[]]$Append,
    [string]$AppendFile,
    [string]$HeadingFrom
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.IO.Compression.FileSystem

$repo = Resolve-Path (Join-Path $PSScriptRoot "..\..\..")
$path = if ([System.IO.Path]::IsPathRooted($Docx)) { $Docx } else { Join-Path $repo $Docx }
if (-not (Test-Path -LiteralPath $path)) { throw "找不到 $path" }

$backupDir = Join-Path $repo ".ops\spec\backup"
New-Item -ItemType Directory -Force -Path $backupDir | Out-Null
$bak = Join-Path $backupDir ("{0}.{1}.bak" -f [System.IO.Path]::GetFileName($path), (Get-Date -Format "yyyyMMdd-HHmmss"))
Copy-Item -LiteralPath $path -Destination $bak
Write-Output "backup -> $bak"

function Esc([string]$s) { $s.Replace('&', '&amp;').Replace('<', '&lt;').Replace('>', '&gt;') }
function Plain([string]$chunk) {
    $t = [regex]::Replace($chunk, '<w:tab[^>]*/>', "`t")
    $t = [regex]::Replace($t, '<w:br[^>]*/>', "`n")
    $t = [regex]::Replace($t, '<[^>]+>', '')
    [System.Net.WebUtility]::HtmlDecode($t)
}
function Runs([string]$chunk) {
    $pPr = [regex]::Match($chunk, '(?s)<w:pPr>.*?</w:pPr>').Value
    $rPr = [regex]::Match($chunk, '(?s)<w:rPr>.*?</w:rPr>').Value
    @{ pPr = $pPr; rPr = $rPr }
}
function MkPara([string]$text, [hashtable]$fmt) {
    '<w:p>' + $fmt.pPr + '<w:r>' + $fmt.rPr + '<w:t xml:space="preserve">' + (Esc $text) + '</w:t></w:r>'
}
function IsToc([string]$chunk) {
    # 目录条目里是 PAGEREF 域或超链接，正文段没有
    $chunk.Contains('PAGEREF') -or $chunk.Contains('w:instrText') -or $chunk.Contains('<w:hyperlink')
}
function Find-Index($parts, [string]$needle) {
    for ($i = 0; $i -lt $parts.Count; $i++) {
        if (-not (Plain $parts[$i]).Contains($needle)) { continue }
        if ($SkipToc -and (IsToc $parts[$i])) { continue }
        return $i
    }
    return -1
}
function Para([string]$text, [hashtable]$fmt) {
    # "H|标题" 用标题模板（需 -HeadingFrom），其余用正文模板
    if ($text.StartsWith('H|') -and $script:headFmt) { MkPara $text.Substring(2) $script:headFmt }
    else { MkPara $text $fmt }
}

$zip = [System.IO.Compression.ZipFile]::OpenRead($path)
$entry = $zip.Entries | Where-Object { $_.FullName -eq 'word/document.xml' }
$sr = New-Object System.IO.StreamReader($entry.Open())
$xml = $sr.ReadToEnd()
$sr.Close()
$zip.Dispose()

$parts = [System.Collections.ArrayList]@($xml -split '</w:p>')
$changed = 0

if ($FindFile) {
    $fp = if ([System.IO.Path]::IsPathRooted($FindFile)) { $FindFile } else { Join-Path $repo $FindFile }
    $Find = (Get-Content -LiteralPath $fp -Raw -Encoding utf8).TrimEnd("`r", "`n")
}
if ($TextFile) {
    $fp = if ([System.IO.Path]::IsPathRooted($TextFile)) { $TextFile } else { Join-Path $repo $TextFile }
    $Text = (Get-Content -LiteralPath $fp -Raw -Encoding utf8).TrimEnd("`r", "`n")
}

if ($AppendFile) {
    $fp = if ([System.IO.Path]::IsPathRooted($AppendFile)) { $AppendFile } else { Join-Path $repo $AppendFile }
    $Append = @(Get-Content -LiteralPath $fp -Encoding utf8 | Where-Object { $_.Trim().Length -gt 0 })
}

$headFmt = $null
if ($HeadingFrom) {
    $h = $parts | Where-Object { (Plain $_).Contains($HeadingFrom) } | Select-Object -First 1
    if (-not $h) { throw "没有找到标题 `"$HeadingFrom`"" }
    $headFmt = Runs $h
}

if ($Find) {
    if (-not $Text) { throw "-Find 需要配 -Text" }
    $hit = Find-Index $parts $Find
    if ($hit -lt 0) { throw "没有找到包含 `"$Find`" 的段落" }
    $fmt = Runs $parts[$hit]
    $open = [regex]::Match($parts[$hit], '<w:p\b[^>]*>').Value
    $lead = $parts[$hit].Substring(0, $parts[$hit].IndexOf($open) + $open.Length)
    $parts[$hit] = $lead + $fmt.pPr + '<w:r>' + $fmt.rPr + '<w:t xml:space="preserve">' + (Esc $Text) + '</w:t></w:r>'
    $changed++
}

if ($InsertAfter) {
    $hit = Find-Index $parts $InsertAfter
    if ($hit -lt 0) { throw "没有找到包含 `"$InsertAfter`" 的段落" }
    $fmt = Runs $parts[$hit]
    $at = $hit + 1
    foreach ($t in $Append) { $parts.Insert($at, (Para $t $fmt)); $at++; $changed++ }
}

if ($InsertBefore) {
    $hit = Find-Index $parts $InsertBefore
    if ($hit -lt 0) { throw "没有找到包含 `"$InsertBefore`" 的段落" }
    # 用前一行的格式；标题行自身带标题样式，插在它前面时要用正文格式
    $fmt = if ($hit -gt 0) { Runs $parts[$hit - 1] } else { Runs $parts[$hit] }
    $at = $hit
    foreach ($t in $Append) { $parts.Insert($at, (Para $t $fmt)); $at++; $changed++ }
}

if ($Append -and -not $InsertAfter -and -not $InsertBefore) {
    $tpl = $parts | Where-Object { $_.Contains('<w:p ') -and (Plain $_).Trim().Length -gt 10 } | Select-Object -First 1
    $fmt = Runs $tpl
    $at = $parts.Count - 1
    foreach ($t in $Append) { $parts.Insert($at, (Para $t $fmt)); $at++; $changed++ }
}

$newXml = ($parts -join '</w:p>')

$tmp = "$path.tmp"
Copy-Item -LiteralPath $path -Destination $tmp -Force
$zipOut = [System.IO.Compression.ZipFile]::Open($tmp, [System.IO.Compression.ZipArchiveMode]::Update)
$e = $zipOut.Entries | Where-Object { $_.FullName -eq 'word/document.xml' }
$e.Delete()
$ne = $zipOut.CreateEntry('word/document.xml', [System.IO.Compression.CompressionLevel]::Optimal)
$w = New-Object System.IO.StreamWriter($ne.Open(), (New-Object System.Text.UTF8Encoding($false)))
$w.Write($newXml)
$w.Close()
$zipOut.Dispose()
Move-Item -LiteralPath $tmp -Destination $path -Force
Write-Output "changed paragraphs = $changed"


