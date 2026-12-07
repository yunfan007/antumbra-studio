# 复制一行表格并改写单元格文字（13.3 的码表按码号逐行加，没有现成空行）。
# 用法：
#   -Clone "K-M001" -Cells @("K-M002","说明","改法")    把第一格是 K-M001 的那行复制一份，
#                                                      紧跟在它后面，三格换成新文字
# 设计取舍：只在 word/document.xml 上做字符串手术——复制整段 <w:tr>（含 tcPr 列宽、pPr 段落样式、
# rPr 字符样式），再逐格把 <w:t> 换成新文字；其余 zip 条目逐字节复制。
# 改前自动备份到 .ops\spec\backup。
param(
    [Parameter(Mandatory = $true)][string]$Docx,
    [Parameter(Mandatory = $true)][string]$Clone,
    [Parameter(Mandatory = $true)][string[]]$Cells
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

$zip = [System.IO.Compression.ZipFile]::OpenRead($path)
$entry = $zip.Entries | Where-Object { $_.FullName -eq 'word/document.xml' }
$sr = New-Object System.IO.StreamReader($entry.Open())
$xml = $sr.ReadToEnd()
$sr.Close()
$zip.Dispose()

# 逐行扫：<w:tr ...> ... </w:tr>，一行的第一个 <w:p> 就是第一格
$rows = [regex]::Matches($xml, '(?s)<w:tr\b.*?</w:tr>')
$target = -1
foreach ($m in $rows) {
    $firstPara = [regex]::Match($m.Value, '(?s)<w:p\b.*?</w:p>')
    if ($firstPara.Success -and (Plain $firstPara.Value).Trim() -eq $Clone) {
        $target = $m.Index
        $rowLen = $m.Length
        $rowText = $m.Value
        break
    }
}
if ($target -lt 0) { throw "没有找到第一格是 `"$Clone`" 的表格行" }

$paras = [regex]::Matches($rowText, '(?s)<w:p\b.*?</w:p>')
if ($paras.Count -lt $Cells.Count) { throw "这一行只有 $($paras.Count) 格，要写 $($Cells.Count) 格" }

# 逐格重写：保留 <w:p ...> 开头与 pPr，保留首个 run 的 rPr，正文换成一个 <w:t>
$newRow = $rowText
$offset = 0
$swaps = @()
for ($i = 0; $i -lt $Cells.Count; $i++) {
    $p = $paras[$i]
    $open = [regex]::Match($p.Value, '<w:p\b[^>]*>').Value
    $pPr = [regex]::Match($p.Value, '(?s)<w:pPr>.*?</w:pPr>').Value
    $rPr = [regex]::Match($p.Value, '(?s)<w:rPr>.*?</w:rPr>').Value
    $fresh = $open + $pPr + '<w:r>' + $rPr + '<w:t xml:space="preserve">' + (Esc $Cells[$i]) + '</w:t></w:r></w:p>'
    $swaps += , @{ at = $p.Index; old = $p.Value; new = $fresh }
}
# 从后往前换，前面的下标才不会失效
for ($i = $swaps.Count - 1; $i -ge 0; $i--) {
    $s = $swaps[$i]
    $newRow = $newRow.Substring(0, $s.at) + $s.new + $newRow.Substring($s.at + $s.old.Length)
}

$newXml = $xml.Substring(0, $target + $rowLen) + $newRow + $xml.Substring($target + $rowLen)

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
Write-Output "cloned row `"$Clone`" -> `"$($Cells[0])`""
