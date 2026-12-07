<#
  检查点（工作段每 15–30 分钟一条，一句话）
  ==========================================
  用法：
    pwsh -File dev\tools\ops\checkpoint.ps1 -Note "W1 清扫完成，gate 脚本落地" [-Item W1]

  写入：.ops\log\checkpoint.md，追加一行 "- [yyyy-MM-dd HH:mm] (项) 内容"
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$Note,
    [string]$Item = ''
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$logDir = Join-Path $repo '.ops\log'
$path = Join-Path $logDir 'checkpoint.md'
if (-not (Test-Path -LiteralPath $logDir)) { New-Item -ItemType Directory -Force -Path $logDir | Out-Null }

if (-not (Test-Path -LiteralPath $path)) {
    $head = @(
        '# 检查点流水',
        '',
        '> 工作段每 15–30 分钟一条。格式：- [时间] (工作项) 一句话。',
        ''
    ) -join "`n"
    Set-Content -LiteralPath $path -Value $head -Encoding UTF8
}

$stamp = (Get-Date).ToString('yyyy-MM-dd HH:mm')
$prefix = if ($Item) { "($Item) " } else { '' }
Add-Content -LiteralPath $path -Value ("- [{0}] {1}{2}" -f $stamp, $prefix, $Note) -Encoding UTF8
Write-Host ("已记录：{0}" -f $Note) -ForegroundColor Green
