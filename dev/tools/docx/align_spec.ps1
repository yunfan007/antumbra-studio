# 在 docx 上做定点替换并追加新章（Word COM）。
# 用法：pwsh -File dev\tools\docx\align_spec.ps1 [-Docx <path>] [-Chapter <txt>] [-DryRun]
# 说明：只做逐条 Find/Replace 与末尾追加，不重排、不改既有样式；改前自动备份到 .ops\spec\backup\。

param(
    [string]$Docx = "..\文档\Penumbra-语言规范-v1.0.docx",
    [string]$Chapter = "dev\tools\docx\ch17.txt",
    [switch]$DryRun
)

$ErrorActionPreference = "Stop"
$repo = Resolve-Path (Join-Path $PSScriptRoot "..\..\..")
$docxPath = Join-Path $repo $Docx
$chapterPath = Join-Path $repo $Chapter
if (-not (Test-Path -LiteralPath $docxPath)) { throw "找不到 $docxPath" }
if (-not (Test-Path -LiteralPath $chapterPath)) { throw "找不到 $chapterPath" }

# 替换表：旧句 -> 新句。只放"陈述与当前口径冲突"的句子，措辞改动留给人。
$pairs = @(
    @{
        old = "C# 风格的别名 int、uint、long、ulong、short、ushort、byte、sbyte、float、double、nint、nuint 同样可读，但规范写法是具体宽度。i32、u8 一类缩写不是本语言类型名，会报错并提示正确写法。用户自定义泛型尚未实现。"
        new = "类型名只有一套：具体宽度名（int8、int16、int32、int64、uint8 至 uint64、float32、float64、nint、uintptr）。int、uint、long、ulong、short、ushort、byte、sbyte、float、double、nuint 与 i32、u8 一类缩写都不是本语言类型名，出现即报错并提示正确写法。用户自定义泛型已实现（fn f<T> 与 struct S<T>，检查期单态化）；仍不支持 where 约束、impl 方法泛型、泛型 enum。"
    },
    @{
        old = "内置泛型容器已单态；用户自定义泛型未开放"
        new = "内置泛型容器已单态；用户自定义泛型已开放（检查期单态化）"
    },
    @{
        old = "用户自定义泛型、运算符重载、宏、反射。"
        new = "运算符重载、宏、反射。"
    },
    @{
        old = "C# 风格的 var n = 1; 也允许，但 IDE 会对每处 var 给出提示；auto、mut 已取消。"
        new = "要省略类型只能写 var（var n = 1;），由右值推导，IDE 对每处 var 给出提示；let 不带类型（let n = 1;）直接报错；auto、mut 已取消。"
    },
    @{
        old = "var 是例外：它作为 C# 兼容的推导局部声明保留，但 IDE 必须对每一处 var 提示改写为 let；原则仍是同一种东西只留一种推荐写法。"
        new = "var 是例外：它是唯一允许省略类型的局部声明，保留可用，但 IDE 必须对每一处 var 提示补类型改写成 let；let 必须带类型，let n = 1; 报错。"
    },
    @{
        old = "本语言推荐用 let 或带类型的声明引入变量；C# 风格的 var 可用，由右值推导类型，IDE 逐处提示。"
        new = "本语言用 let 引入变量且必须写类型（let n: int32 = 1;）；要省略类型只能写 var，由右值推导，IDE 逐处提示。"
    },
    @{
        old = "var 允许但 IDE 提示改写为 let。"
        new = "var 允许但 IDE 提示补类型改写为 let；let 不带类型报错。"
    },
    @{
        old = "（后者为等价写法）"
        new = "（后者已作废，只保留反引号模板串，见 17.8）"
    }
)

$backupDir = Join-Path $repo ".ops\spec\backup"
New-Item -ItemType Directory -Force -Path $backupDir | Out-Null
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$backup = Join-Path $backupDir ("语言规范-{0}.docx" -f $stamp)
Copy-Item -LiteralPath $docxPath -Destination $backup -Force
Write-Host ("备份：{0}" -f $backup)

$word = New-Object -ComObject Word.Application
$word.Visible = $false
$word.DisplayAlerts = 0
$doc = $word.Documents.Open($docxPath, $false, $false)

try {
    foreach ($p in $pairs) {
        $find = $doc.Content.Find
        $find.ClearFormatting()
        $find.Replacement.ClearFormatting()
        $find.Text = $p.old
        $find.Forward = $true
        $find.Wrap = 1   # wdFindContinue
        $find.MatchCase = $true
        $find.MatchWildcards = $false
        if ($find.Execute($p.old, $false, $false, $false, $false, $false, $true, 1, $false, $p.new, 2)) {
            Write-Host ("  替换成功：{0}…" -f $p.old.Substring(0, [Math]::Min(24, $p.old.Length)))
        } else {
            Write-Host ("  未命中（可能措辞已变）：{0}…" -f $p.old.Substring(0, [Math]::Min(24, $p.old.Length))) -ForegroundColor Yellow
        }
    }

    # 追加新章
    $lines = Get-Content -LiteralPath $chapterPath -Encoding UTF8
    $end = $doc.Content
    $end.Collapse(0)   # wdCollapseEnd
    $rng = $doc.Content
    $rng.Collapse(0)
    foreach ($line in $lines) {
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        $kind = $line.Substring(0, 3)
        $text = $line.Substring(3)
        $rng.InsertParagraphAfter()
        $rng = $doc.Paragraphs.Last.Range
        $rng.Text = $text
        switch ($kind) {
            "#H " { $doc.Paragraphs.Last.Style = "标题 1" }
            "#S " { $doc.Paragraphs.Last.Style = "标题 2" }
            default { $doc.Paragraphs.Last.Style = "正文" }
        }
    }

    foreach ($toc in $doc.TablesOfContents) { $toc.Update() }
    $doc.Repaginate()

    if ($DryRun) {
        Write-Host "DryRun：不保存"
        $doc.Close($false)
    } else {
        $doc.Save()
        $doc.Close($true)
        Write-Host "已保存"
    }
}
finally {
    [System.Runtime.InteropServices.Marshal]::ReleaseComObject($doc) | Out-Null
    $word.Quit()
    [System.Runtime.InteropServices.Marshal]::ReleaseComObject($word) | Out-Null
}
