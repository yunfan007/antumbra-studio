# 把结构体里的 C# 顺序字段 `int32 x;` 改成 `x: int32;`（规范 17.8 禁止旧式字段声明）。
# 只动 struct/class 块的第一层字段，函数体里的同名语句不碰。
# 用法：pwsh -File dev\tools\migrate_struct_fields.ps1 [-Files <paths>] [-DryRun]

param(
    [string[]]$Files,
    [switch]$DryRun
)

$ErrorActionPreference = "Stop"
$repo = Resolve-Path (Join-Path $PSScriptRoot "..\..")
if (-not $Files -or $Files.Count -eq 0) {
    $Files = @(Get-ChildItem (Join-Path $repo "src\bcl") -Filter *.pnb | ForEach-Object { $_.FullName }) +
             @(Get-ChildItem (Join-Path $repo "dev\examples") -Recurse -Filter *.pnb | ForEach-Object { $_.FullName })
}

$typePat = 'int8|int16|int32|uint8|uint16|uint32|int|uint|float32|float|bool|intptr|uintptr|char|WStr|WStrBuf|Bytes|BytesMut|String|Var'
$fieldRe = "^\s*([A-Za-z_][\w.]*(?:<[^;{}]+>)?)\s+([A-Za-z_]\w*)\s*;\s*$"
$openRe = '^\s*(?:\[[^\]]*\]\s*)*(?:public\s+|private\s+|protected\s+|internal\s+|safe\s+|linear\s+|exclusive\s+|static\s+|readonly\s+)*(struct|class)\b'
$fnRe = '^\s*(?:async\s+)?(?:fn|def)\b'
$implRe = '^\s*impl\b'

$total = 0
foreach ($f in $Files) {
    if (-not (Test-Path -LiteralPath $f)) { continue }
    $lines = Get-Content -LiteralPath $f
    $stack = New-Object System.Collections.Generic.List[string]
    $changed = 0
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $line = $lines[$i]
        $trim = $line.Trim()
        $opens = ([regex]::Matches($line, '\{')).Count
        $closes = ([regex]::Matches($line, '\}')).Count

        if ($stack.Count -gt 0 -and $stack[$stack.Count - 1] -eq 'S' -and $trim -match $fieldRe) {
            $m = [regex]::Match($line, $fieldRe)
            $indent = $line.Substring(0, $line.Length - $line.TrimStart().Length)
            $lines[$i] = "$indent$($m.Groups[2].Value): $($m.Groups[1].Value);"
            $changed++
        }

        # 关闭块先结算，再登记新开的块
        if ($closes -gt 0) {
            for ($k = 0; $k -lt $closes; $k++) {
                if ($stack.Count -gt 0) { $stack.RemoveAt($stack.Count - 1) }
            }
        }
        if ($opens -gt 0) {
            $kind = 'X'
            if ($trim -match $openRe) { $kind = 'S' }
            elseif ($trim -match $fnRe -or $trim -match $implRe) { $kind = 'F' }
            for ($k = 0; $k -lt $opens; $k++) { $stack.Add($kind) }
        }
    }
    if ($changed -gt 0) {
        if (-not $DryRun) { Set-Content -LiteralPath $f -Value $lines -Encoding utf8 }
        Write-Host ("{0}: {1} 处" -f (Split-Path $f -Leaf), $changed)
        $total += $changed
    }
}
Write-Host ("合计 {0} 处" -f $total)
