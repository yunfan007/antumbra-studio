# Krait 规范（docs\Krait-语言规范-v0.1.docx）的类型名对齐：与 Penumbra 17.11 同一套名字，
# 六十四位不写后缀（int / uint / float），int 不是 C# 的 int。
# 同 rename_types.ps1：直接改 OOXML，段落内命中即压成单 run 写回。
# 用法：pwsh -File dev\tools\docx\rename_types_krait.ps1 [-Docx <path>] [-DryRun]

param(
    [string]$Docx = "..\文档\Krait-语言规范-v0.1.docx",
    [switch]$DryRun
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$repo = Resolve-Path (Join-Path $PSScriptRoot "..\..\..")
$docxPath = Join-Path $repo $Docx
if (-not (Test-Path -LiteralPath $docxPath)) { throw "找不到 $docxPath" }

$pairs = @(
    @{ old = "int int8 int16 int32 int64 uint uint8 uint16 uint32 uint64 float float32 decimal"; new = "int int8 int16 int32 uint uint8 uint16 uint32 float float32 decimal" },
    @{ old = "int8 int16 int32 int64"; new = "int8 int16 int32 int" },
    @{ old = "uint8 uint16 uint32 uint64"; new = "uint8 uint16 uint32 uint" },
    @{ old = "int64 的别名，默认整数"; new = "六十四位有符号整数，默认整数" },
    @{ old = "uint64 的别名"; new = "六十四位无符号整数" },
    @{ old = "int / int32_t"; new = "int32 / int32_t" },
    @{ old = "int64 uint64"; new = "int uint" },
    @{ old = "int64 / uint64 / int / uint"; new = "int / uint" },
    @{ old = "改 int32 / 改 int64"; new = "改 int32 / 改 int" },
    @{ old = "并给出 int32 或 int64 的改法"; new = "并给出 int32 或 int 的改法" }
)

$backupDir = Join-Path $repo ".ops\spec\backup"
New-Item -ItemType Directory -Force -Path $backupDir | Out-Null
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$backup = Join-Path $backupDir ("Krait-语言规范-{0}.docx" -f $stamp)
Copy-Item -LiteralPath $docxPath -Destination $backup -Force
Write-Host ("备份：{0}" -f $backup)

function Get-ParaText($p) {
    $ts = $p.GetElementsByTagName("w:t")
    $sb = New-Object System.Text.StringBuilder
    foreach ($t in $ts) { [void]$sb.Append($t.InnerText) }
    $sb.ToString()
}

function Set-ParaText($p, $text) {
    $ts = $p.GetElementsByTagName("w:t")
    if ($ts.Count -eq 0) { return $false }
    $first = $ts[0]
    $first.InnerText = $text
    # 必须用保留前缀 xml 建属性；SetAttribute(本地名, 命名空间, 值) 会让序列化器
    # 自造 d8p1 之类的前缀去绑 XML 命名空间，Word 直接判定文件损坏。
    $xa = $first.OwnerDocument.CreateAttribute("xml", "space", "http://www.w3.org/XML/1998/namespace")
    $xa.Value = "preserve"
    [void]$first.Attributes.Append($xa)
    for ($i = 1; $i -lt $ts.Count; $i++) { $ts.Item($i).InnerText = "" }
    return $true
}

$zip = [System.IO.Compression.ZipFile]::Open($docxPath, 'Update')
try {
    $entry = $zip.Entries | Where-Object { $_.FullName -eq "word/document.xml" }
    if (-not $entry) { throw "docx 里没有 word/document.xml" }
    $sr = New-Object System.IO.StreamReader($entry.Open(), [System.Text.Encoding]::UTF8)
    $xmlText = $sr.ReadToEnd()
    $sr.Close()

    $xml = New-Object System.Xml.XmlDocument
    $xml.PreserveWhitespace = $true
    $xml.LoadXml($xmlText)

    $paras = $xml.GetElementsByTagName("w:p")
    Write-Host ("段落数：{0}" -f $paras.Count)

    $pending = [System.Collections.ArrayList]::new()
    foreach ($p in $pairs) { [void]$pending.Add([pscustomobject]@{ old = $p.old; new = $p.new; done = $false }) }

    foreach ($para in $paras) {
        $text = Get-ParaText $para
        if ([string]::IsNullOrEmpty($text)) { continue }
        foreach ($pd in $pending) {
            if ($pd.done -or -not $text.Contains($pd.old)) { continue }
            if (Set-ParaText $para ($text.Replace($pd.old, $pd.new))) {
                Write-Host ("  替换：{0}…" -f $pd.old.Substring(0, [Math]::Min(24, $pd.old.Length)))
            }
            $pd.done = $true
            break
        }
    }

    foreach ($pd in $pending) {
        if (-not $pd.done) { Write-Host ("  未命中：{0}…" -f $pd.old.Substring(0, [Math]::Min(24, $pd.old.Length))) -ForegroundColor Yellow }
    }

    if ($DryRun) {
        Write-Host "DryRun：不写回"
    } else {
        $out = $xml.OuterXml
        $entry.Delete()
        $newEntry = $zip.CreateEntry("word/document.xml")
        $sw = New-Object System.IO.StreamWriter($newEntry.Open(), (New-Object System.Text.UTF8Encoding($false)))
        $sw.Write($out)
        $sw.Flush()
        $sw.Close()
        Write-Host "已写回 word/document.xml"
    }
}
finally {
    $zip.Dispose()
}
