# 公测版类型改名（17.11）的 docx 定点替换——直接改 OOXML，不启动 Word。
# 背景：本机 Word 自动化实例在 Open 阶段反复挂起（隐藏实例被恢复窗格挡住）。
# 做法：按段落取全部 <w:t> 拼成纯文本，命中后把该段落压成单个 run 写回。
# 代价：命中段落内部的局部格式（如句内加粗）会被拉平；段落样式与表格结构不变。
# 改前备份到 .ops\spec\backup\。
# 用法：pwsh -File dev\tools\docx\rename_types.ps1 [-Docx <path>] [-DryRun]

param(
    [string]$Docx = "..\文档\Penumbra-语言规范-v1.0.docx",
    [switch]$DryRun
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$repo = Resolve-Path (Join-Path $PSScriptRoot "..\..\..")
$docxPath = Join-Path $repo $Docx
if (-not (Test-Path -LiteralPath $docxPath)) { throw "找不到 $docxPath" }

$pairs = @(
    @{ old = "int8 int16 int32 int64"; new = "int8 int16 int32 int" },
    @{ old = "uint8 uint16 uint32 uint64"; new = "uint8 uint16 uint32 uint" },
    @{ old = "float32 float64"; new = "float32 float" },
    @{
        old = "类型名只有一套：具体宽度名（int8、int16、int32、int64、uint8 至 uint64、float32、float64、nint、uintptr）。int、uint、long、ulong、short、ushort、byte、sbyte、float、double、nuint 与 i32、u8 一类缩写都不是本语言类型名，出现即报错并提示正确写法。"
        new = "类型名只有一套，且都能直接念出宽度：六十四位不写后缀（int、uint、float），其余写位数（int8、int16、int32、uint8、uint16、uint32、float32），指针宽度写 intptr、uintptr。int 是六十四位整数，不是 C# 的 int；int 与 uint 是正式类型名，long、short 这类才是禁用词。旧拼写（i8 至 i64、u8 至 u64、f32、f64 的宽度缩写，以及 int64、uint64、float64）一律不是本语言类型名，出现即报 PN-T101 并提示新写法。"
    },
    @{
        old = "int32 赋给 int64 变量必须 as int64；字面量会按上下文适配（let n: int64 = 1; 合法）。"
        new = "int32 赋给 int 变量必须 as int；字面量会按上下文适配（let n: int = 1; 合法）。"
    },
    @{ old = "默认 float64"; new = "默认 float" },
    @{ old = "int、int32、int64、uint32、uint64"; new = "int、int32、uint32" },
    @{ old = "float32、float64"; new = "float32、float" },
    @{ old = "已落地：PN-L001、PN-S001、"; new = "已落地：PN-L001、PN-S001、PN-T101、" },
    @{
        old = "int、uint、long、ulong、short、ushort、byte、sbyte、float、double、nuint 以及 i32、u8 一类缩写"
        new = "旧类型名的宽度缩写（i8 至 i64、u8 至 u64、f32、f64）与 int64、uint64、float64（int 与 uint 是六十四位正式类型名，long、ulong、short、ushort、byte、sbyte、double、nint、nuint 才是禁用词）"
    }
)
$anchor = "rc.2–rc.7 的 CLA 历史不再作为现行语义。"
$revText = "修订记录（2026-12-05）：类型名统一为可直读写法，int、uint、float 为六十四位；int64、uint64、float64 与 i8 至 f64 一类缩写一律硬错，诊断码 PN-T101 并给出新写法。"

$backupDir = Join-Path $repo ".ops\spec\backup"
New-Item -ItemType Directory -Force -Path $backupDir | Out-Null
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$backup = Join-Path $backupDir ("语言规范-{0}.docx" -f $stamp)
Copy-Item -LiteralPath $docxPath -Destination $backup -Force
Write-Host ("备份：{0}" -f $backup)

function Get-ParaText($p) {
    $ts = $p.GetElementsByTagName("w:t")
    $sb = New-Object System.Text.StringBuilder
    foreach ($t in $ts) { [void]$sb.Append($t.InnerText) }
    $sb.ToString()
}

# 把段落的全部 <w:t> 合并成一个（保留第一个 run 的格式），段落样式与表格结构不变
function Set-ParaText($p, $text) {
    $ts = $p.GetElementsByTagName("w:t")
    if ($ts.Count -eq 0) { return $false }
    $first = $ts[0]
    $first.InnerText = $text
    # 用保留前缀 xml 建属性；SetAttribute(本地名,命名空间,值) 会序列化出自造的
    # d8p1 前缀去绑 XML 命名空间，违反 XML 规范，Word 会判定整份文件损坏。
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

    $revAnchorPara = $null
    foreach ($para in $paras) {
        $text = Get-ParaText $para
        if ([string]::IsNullOrEmpty($text)) { continue }
        if ($null -eq $revAnchorPara -and $text.Contains($anchor)) { $revAnchorPara = $para }
        foreach ($pd in $pending) {
            if ($pd.done -or -not $text.Contains($pd.old)) { continue }
            $newText = $text.Replace($pd.old, $pd.new)
            if (Set-ParaText $para $newText) {
                Write-Host ("  替换：{0}…" -f $pd.old.Substring(0, [Math]::Min(24, $pd.old.Length)))
            }
            $pd.done = $true
            break
        }
    }

    foreach ($pd in $pending) {
        if (-not $pd.done) { Write-Host ("  未命中：{0}…" -f $pd.old.Substring(0, [Math]::Min(24, $pd.old.Length))) -ForegroundColor Yellow }
    }

    # 修订记录：在锚点段落之后插一段，克隆它的 pPr 保持样式
    $allText = ($paras | ForEach-Object { Get-ParaText $_ }) -join "`n"
    if ($allText.Contains($revText)) {
        Write-Host "  修订记录行已存在，跳过"
    } elseif ($null -ne $revAnchorPara) {
        $importText = $xml.ImportNode($revAnchorPara, $true)
        $wNs = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
        $newP = $xml.CreateElement("w", "p", $wNs)
        $oldPPr = $revAnchorPara.GetElementsByTagName("w:pPr")
        if ($oldPPr.Count -gt 0) {
            [void]$newP.AppendChild($xml.ImportNode($oldPPr.Item(0), $true))
        }
        $r = $xml.CreateElement("w", "r", $wNs)
        $t = $xml.CreateElement("w", "t", $wNs)
        $xa2 = $xml.CreateAttribute("xml", "space", "http://www.w3.org/XML/1998/namespace")
        $xa2.Value = "preserve"
        [void]$t.Attributes.Append($xa2)
        $t.InnerText = $revText
        [void]$r.AppendChild($t)
        [void]$newP.AppendChild($r)
        [void]$revAnchorPara.ParentNode.InsertAfter($newP, $revAnchorPara)
        Write-Host "  已插入修订记录行"
    } else {
        Write-Host "  未命中锚点，修订记录未加" -ForegroundColor Yellow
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
