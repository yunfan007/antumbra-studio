# 把《Penumbra 语言规范 v1.0》docx 重新排成书：docx → markdown → LaTeX → PDF
# 用法：pwsh -NoProfile -File build-spec.ps1
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$docx = Join-Path (Split-Path -Parent (Split-Path -Parent $here)) '文档\Penumbra-语言规范-v1.0.docx'
$env:PATH = "C:\Users\YunFanBai\AppData\Local\Programs\MiKTeX\miktex\bin\x64;$env:PATH"

Write-Host '== 1/5 docx → markdown'
& pandoc $docx -t markdown -o (Join-Path $here 'spec.md') --wrap=none
if ($LASTEXITCODE -ne 0) { throw 'pandoc 转换失败' }

Write-Host '== 2/5 清洗：去 docx 自带目录、区分代码块与引用块'
$lines = [IO.File]::ReadAllLines((Join-Path $here 'spec.md'))
$lines = $lines | Where-Object { $_ -notmatch '^\[[^\]]+\]\(#' }

$out = New-Object System.Collections.Generic.List[string]
$i = 0
$codeCount = 0
$quoteCount = 0
# 像代码的行：声明关键字、箭头、行尾分号/花括号
$codeHint = '^\s*(namespace|using|fn|let|const|struct|type|enum|handle|interface|class|import|extern|return|if|else|for|while|switch|match|case|try|catch|finally|guard|async|await|deinit|pub|static|self|//|#|\}|\{)' + '|->|;\s*$|\{\s*$'
while ($i -lt $lines.Count) {
    if ($lines[$i] -match '^>') {
        $buf = @()
        while ($i -lt $lines.Count -and $lines[$i] -match '^>') {
            $buf += ($lines[$i] -replace '^> ?', '')
            $i++
        }
        while ($buf.Count -gt 0 -and $buf[0].Trim() -eq '') { $buf = $buf[1..($buf.Count - 1)] }
        while ($buf.Count -gt 0 -and $buf[-1].Trim() -eq '') { $buf = $buf[0..($buf.Count - 2)] }
        if ($buf.Count -eq 0) { continue }
        $hits = ($buf | Where-Object { $_ -match $codeHint }).Count
        if ($hits -gt 0 -and $hits -ge [Math]::Ceiling($buf.Count / 2)) {
            $codeCount++
            $out.Add('')
            $out.Add('```text')
            foreach ($b in $buf) {
                if ($b.Trim() -ne '') {
                    $out.Add([regex]::Replace($b, '\\([\\`*_{}\[\]()#+\-.!<>""$%&/])', '$1'))
                }
            }
            $out.Add('```')
            $out.Add('')
        } else {
            $quoteCount++
            $out.Add('')
            foreach ($b in $buf) { $out.Add('> ' + $b) }
            $out.Add('')
        }
        continue
    }
    $out.Add($lines[$i])
    $i++
}

Write-Host '== 3/5 反斜杠路径改成行内代码（否则 LaTeX 把 \t 当命令）'
$final = New-Object System.Collections.Generic.List[string]
$inFence = $false
$pathFix = 0
foreach ($ln in $out) {
    if ($ln -match '^```') { $inFence = -not $inFence; $final.Add($ln); continue }
    if ($inFence) { $final.Add($ln); continue }
    # 形如 dev\tests\run_corona.ps1、krait\src\vm.rs 的路径
    $new = [regex]::Replace($ln, '(?<![\w`\\])([A-Za-z0-9_.\-]+(?:\\[A-Za-z0-9_.\-]+)+)', {
            param($m)
            '`' + $m.Value + '`'
        })
    if ($new -ne $ln) { $pathFix++ }
    $final.Add($new)
}

Write-Host '== 3.5/5 标题去掉手写编号（LaTeX 会自己编），附录前切 \appendix'
$norm = New-Object System.Collections.Generic.List[string]
$inFence2 = $false
foreach ($ln in $final) {
    if ($ln -match '^```') { $inFence2 = -not $inFence2; $norm.Add($ln); continue }
    if ($inFence2) { $norm.Add($ln); continue }
    $x = $ln
    if ($x -match '^# ') {
        $x = [regex]::Replace($x, '^# 第\s*\d+\s*章[\s\u3000]*', '# ')
        $x = [regex]::Replace($x, '^# 附录\s*[A-Za-z][\s\u3000]*', '# ')
        if ($x -match '^# 投影文件产生式\s*$') {
            $norm.Add('```{=latex}'); $norm.Add('\appendix'); $norm.Add('```'); $norm.Add('')
        }
    }
    $x = [regex]::Replace($x, '^(#{1,4})\s+\d+(?:\.\d+)*[\s\u3000]+', '$1 ')
    $norm.Add($x)
}
$final = $norm
Write-Host '== 3.6/5 删 docx 手工封面块、**x** 转 \textbf、修 "1\." 列表编号、统一版本号'
$pre = New-Object System.Collections.Generic.List[string]
$coverEnd = -1
for ($k = 0; $k -lt [Math]::Min(30, $final.Count); $k++) {
    if ($final[$k] -match '^说明：') { $coverEnd = $k; break }
}
if ($coverEnd -gt 0) {
    $head = ($final[0..($coverEnd - 1)] -join "`n")
    if ($head -match '@COVER') {
        for ($k = $coverEnd; $k -lt $final.Count; $k++) { $pre.Add($final[$k]) }
        $final = $pre
    }
}
$fixedList = New-Object System.Collections.Generic.List[string]
$inFence3 = $false
foreach ($ln in $final) {
    if ($ln -match '^```') { $inFence3 = -not $inFence3; $fixedList.Add($ln); continue }
    if ($inFence3) { $fixedList.Add($ln); continue }
    $x = $ln
    if ($x -match '^\s{2,}\S' -or $x -match '\|') {
        $x = [regex]::Replace($x, '\*\*(.+?)\*\*', '$1')
        $x = [regex]::Replace($x, '\\textbf\{([^{}]*)\}', '$1')
    }
    else { $x = [regex]::Replace($x, '\*\*(.+?)\*\*', '\textbf{$1}') }
    $x = [regex]::Replace($x, '(?m)^(\d+)\\\.\s', '$1. ')
    $x = $x.Replace('1.0.0-rc.9', '1.0.0').Replace('内部评审稿', '发布版')
    $fixedList.Add($x)
}
$final = $fixedList
Write-Host '== 3.7/5 反转义 ** 与引号 → \textbf，删 docx 封面块 / @COVER'
$f3 = New-Object System.Collections.Generic.List[string]
$inF4 = $false
foreach ($ln in $final) {
    if ($ln -match '^```') { $inF4 = -not $inF4; $f3.Add($ln); continue }
    if ($inF4) { $f3.Add($ln); continue }
    $x = $ln.Replace('\*\*', '**').Replace('\"', '"').Replace('\*', '*')
    if ($x -match '^\s{2,}\S' -or $x -match '\|') {
        $x = [regex]::Replace($x, '\*\*(.+?)\*\*', '$1')
        $x = [regex]::Replace($x, '\\textbf\{([^{}]*)\}', '$1')
    }
    else { $x = [regex]::Replace($x, '\*\*(.+?)\*\*', '\textbf{$1}') }
    $f3.Add($x)
}
$idx = -1
for ($k = 0; $k -lt [Math]::Min(40, $f3.Count); $k++) { if ($f3[$k] -match '^说明：') { $idx = $k; break } }
if ($idx -gt 0) { $f3 = $f3[$idx..($f3.Count - 1)] }
$f4 = New-Object System.Collections.Generic.List[string]
foreach ($ln in $f3) {
    if ($ln -match '@COVER') { continue }
    if ($ln -match '^目\s*录\s*$') { continue }
    $f4.Add($ln)
}
$final = $f4
while ($final.Count -gt 0) {
    $h = $final[0]
    if ($h.Trim() -eq '' -or $h -match '^说明：' -or $h -match '\\textbf\{目') { $final.RemoveAt(0) } else { break }
}
Write-Host '== 3.9/5 中文直引号转中文弯引号（否则 pandoc 会排成两个右引号）'
$f5 = New-Object System.Collections.Generic.List[string]
$inF5 = $false
foreach ($ln in $final) {
    if ($ln -match '^```') { $inF5 = -not $inF5; $f5.Add($ln); continue }
    if ($inF5) { $f5.Add($ln); continue }
    if ($ln -notmatch '[\u4e00-\u9fa5]' -or $ln -notmatch '"' -or $ln -match '`') { $f5.Add($ln); continue }
    $chars = $ln.ToCharArray()
    $open = $true
    for ($k = 0; $k -lt $chars.Length; $k++) {
        if ($chars[$k] -eq '"') {
            if ($open) { $chars[$k] = [char]0x201C } else { $chars[$k] = [char]0x201D }
            $open = -not $open
        }
    }
    $f5.Add((-join $chars))
}
$final = $f5
$text = ($final -join "`r`n")
$text = $text -replace '\*\*目\s*录\*\*', ''
$text = [regex]::Replace($text, '(\r?\n[ \t]*){3,}', "`r`n`r`n")
[IO.File]::WriteAllText((Join-Path $here 'spec.md'), $text, (New-Object System.Text.UTF8Encoding($false)))
Write-Host "   代码块 $codeCount / 引用块 $quoteCount / 路径修正 $pathFix"

Write-Host '== 4/5 markdown → LaTeX'
& pandoc (Join-Path $here 'spec.md') -f markdown -t latex --top-level-division=chapter -o (Join-Path $here 'body.tex')
if ($LASTEXITCODE -ne 0) { throw 'pandoc 生成 LaTeX 失败' }

$t = [IO.File]::ReadAllText((Join-Path $here 'body.tex'))
# pandoc 的高亮代码块 → 统一的 pnblock（listings）
$rx = [regex]'\\begin\{Shaded\}\s*\\begin\{Highlighting\}\[\]\s*([\s\S]*?)\s*\\end\{Highlighting\}\s*\\end\{Shaded\}'
$t = $rx.Replace($t, {
        param($m)
        $ls = $m.Groups[1].Value -split "`r?`n"
        $buf = New-Object System.Collections.Generic.List[string]
        foreach ($ln in $ls) {
            if ($ln.Trim() -eq '') { continue }
            $x = $ln -replace '^\\NormalTok\{(.*)\}$', '$1'
            $x = $x.Replace('\textgreater{}', '>').Replace('\textless{}', '<')
            $x = $x.Replace('\{', '{').Replace('\}', '}').Replace('{-}', '-')
            $x = $x.Replace('\_', '_').Replace('\&', '&').Replace('\%', '%').Replace('\#', '#').Replace('\$', '$')
            $x = $x.Replace('\textasciitilde{}', '~').Replace('\textbackslash{}', '\').Replace('\ldots{}', '...')
            $buf.Add($x)
        }
        "\begin{pnblock}`r`n" + ($buf -join "`r`n") + "`r`n\end{pnblock}"
    })
# 长表：pandoc 的 longtable + \real 列宽在本机 MiKTeX 上会炸；改成 tabularx + X 自适应列宽
$t = $t.Replace('\begin{longtable}[]', '\begin{tabularx}{\linewidth}')
$t = $t.Replace('\begin{longtable}{', '\begin{tabularx}{\linewidth}{@{}')
$t = $t.Replace('\end{longtable}', '\end{tabularx}')
$t = [regex]::Replace($t, '\(\s*\\linewidth\s*-\s*\d+\\tabcolsep\s*\)\s*\*\s*\\real\{([0-9.]+)\}', '$1\linewidth')
$t = [regex]::Replace($t, '>[{]\\ragged(right|left|center)\\arraybackslash[}]p\{[^{}]*\}', '>{\raggedright\arraybackslash}X')
$t = [regex]::Replace($t, '>\{(raggedright|raggedleft|centering)\\arraybackslash\}p\{[^{}]*\}', '>{\raggedright\arraybackslash}X')
$t = [regex]::Replace($t, 'p\{[0-9.]*\\linewidth\}', 'X')
$t = [regex]::Replace($t, '>[{]\\ragged(right|left|center)\\arraybackslash[}][lr]', '>{\raggedright\arraybackslash}X')
$t = [regex]::Replace($t, '\\begin\{minipage\}\[b\]\{\\linewidth\}(\\centering|\\raggedright|\\raggedleft)?', '')
$t = $t.Replace('\end{minipage}', '')
$t = [regex]::Replace($t, '(?m)^\\endhead\s*$\r?\n', '')
$t = [regex]::Replace($t, '\\bottomrule\\noalign\{\}\s*\r?\n\\endlastfoot\r?\n', '')
[IO.File]::WriteAllText((Join-Path $here 'body.tex'), $t, (New-Object System.Text.UTF8Encoding($false)))

# 表格二次替换：md 里的 simple table 按字符宽度切列，中文会切错；改用 docx 直出的 latex 表格
Write-Host '== 3.8/5 用 docx 直出的表格替换 md 表格（修正中文列错位）'
$directTex = (& pandoc $docx -f docx -t latex) -join "`n"
$tabList = New-Object System.Collections.Generic.List[string]
$cur = $null
foreach ($ln in ($directTex -split "`r?`n")) {
    if ($ln -match '^\\begin\{longtable\}') { $cur = New-Object System.Collections.Generic.List[string]; $cur.Add($ln); continue }
    if ($null -ne $cur) {
        $cur.Add($ln)
        if ($ln -match '^\\end\{longtable\}') { $tabList.Add(($cur -join "`r`n")); $cur = $null }
    }
}
$tabFixed = New-Object System.Collections.Generic.List[string]
foreach ($tb in $tabList) {
    $x = $tb.Replace('\begin{longtable}[]', '\begin{tabularx}{\linewidth}').Replace('\begin{longtable}{', '\begin{tabularx}{\linewidth}{@{}')
    $x = $x.Replace('\end{longtable}', '\end{tabularx}')
    $x = [regex]::Replace($x, '\(\s*\\linewidth\s*-\s*\d+\\tabcolsep\s*\)\s*\*\s*\\real\{([0-9.]+)\}', '$1\linewidth')
    $x = [regex]::Replace($x, '>[{]\\ragged(right|left|center)\\arraybackslash[}]p\{[^{}]*\}', '>{\raggedright\arraybackslash}X')
    $x = [regex]::Replace($x, '>\{(raggedright|raggedleft|centering)\\arraybackslash\}p\{[^{}]*\}', '>{\raggedright\arraybackslash}X')
    $x = [regex]::Replace($x, 'p\{[0-9.]*\\linewidth\}', 'X')
    $x = [regex]::Replace($x, '\\end\{minipage\}\s*&\s*\\begin\{minipage\}\[b\]\{\\linewidth\}(\\centering|\\raggedright|\\raggedleft)?', ' & ')
    $x = [regex]::Replace($x, '\\begin\{minipage\}\[b\]\{\\linewidth\}(\\centering|\\raggedright|\\raggedleft)?\s*', '')
    $x = $x.Replace('\end{minipage}', '')
    $x = [regex]::Replace($x, '\\endhead\s*', '')
    $x = [regex]::Replace($x, '\\bottomrule\\noalign\{\}\s*\\endlastfoot\s*', '')
    $tabFixed.Add($x)
}
$t = [IO.File]::ReadAllText((Join-Path $here 'body.tex'))
$startMark = '\begin{tabularx}{\linewidth}{@{}'
$endMark = '\end{tabularx}'
$sb2 = New-Object System.Text.StringBuilder
$pos = 0
$tabIdx = 0
while ($true) {
    $ix = $t.IndexOf($startMark, $pos)
    if ($ix -lt 0) { break }
    $endIx = $t.IndexOf($endMark, $ix)
    if ($endIx -lt 0) { break }
    $endIx = $endIx + $endMark.Length
    [void]$sb2.Append($t.Substring($pos, $ix - $pos))
    if ($tabIdx -lt $tabFixed.Count) { [void]$sb2.Append($tabFixed[$tabIdx]) } else { [void]$sb2.Append($t.Substring($ix, $endIx - $ix)) }
    $tabIdx++
    $pos = $endIx
}
[void]$sb2.Append($t.Substring($pos))
$t = $sb2.ToString()
Write-Host ("   表格替换 " + $tabIdx + " / " + $tabFixed.Count)
[IO.File]::WriteAllText((Join-Path $here 'body.tex'), $t, (New-Object System.Text.UTF8Encoding($false)))

Write-Host '== 5/5 xelatex ×3'
Push-Location $here
try {
    foreach ($n in 1..3) {
        & xelatex -interaction=nonstopmode main.tex | Out-Null
        if (-not (Test-Path 'main.pdf')) { throw "第 $n 遍 xelatex 没出 PDF" }
    }
    Copy-Item -LiteralPath 'main.pdf' -Destination 'Penumbra-语言规范-v1.0.pdf' -Force
} finally { Pop-Location }

$pdf = Get-Item (Join-Path $here 'Penumbra-语言规范-v1.0.pdf')
Write-Host ("完成：{0}（{1:N1} MB）" -f $pdf.FullName, ($pdf.Length / 1MB)) -ForegroundColor Green
