<#
  收尾窗口判定（工作段不调用；只在决定“能不能做装包/注册表/录屏”之前问一次）
  =====================================================================
  口径：窗口从开窗时刻起，到下一个 06:30 关闭。
  开窗状态存在 .ops\window.json：{ "opened_at": "...", "closes_at": "..." }

  用法：
    pwsh -File dev\tools\ops\timegate.ps1            # 查询：开=0，关=1
    pwsh -File dev\tools\ops\timegate.ps1 -Open      # 现在开窗，写到下一个 06:30

  退出码：0 窗口开放；1 窗口关闭；2 状态文件损坏。
#>
[CmdletBinding()]
param(
    [switch]$Open,
    [string]$CloseAt = '06:30'
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$statePath = Join-Path $repo '.ops\window.json'

function Get-NextClose {
    param([datetime]$From, [string]$Clock)
    $parts = $Clock.Split(':')
    $h = [int]$parts[0]; $m = [int]$parts[1]
    $today = $From.Date.AddHours($h).AddMinutes($m)
    if ($today -gt $From) { return $today }
    return $today.AddDays(1)
}

if ($Open) {
    $now = Get-Date
    $close = Get-NextClose -From $now -Clock $CloseAt
    $obj = [ordered]@{
        opened_at = $now.ToString('yyyy-MM-dd HH:mm:ss')
        closes_at = $close.ToString('yyyy-MM-dd HH:mm:ss')
        clock     = $CloseAt
    }
    $dir = Split-Path -Parent $statePath
    if (-not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    ($obj | ConvertTo-Json) | Set-Content -LiteralPath $statePath -Encoding UTF8
    Write-Host ("窗口已开：{0} → {1}" -f $obj.opened_at, $obj.closes_at) -ForegroundColor Green
    exit 0
}

if (-not (Test-Path -LiteralPath $statePath)) {
    Write-Host '窗口关闭：没有 .ops\window.json，需要收尾操作时显式 -Open' -ForegroundColor Yellow
    exit 1
}

try {
    $state = Get-Content -LiteralPath $statePath -Raw -Encoding UTF8 | ConvertFrom-Json
    $close = [datetime]::Parse($state.closes_at)
} catch {
    Write-Host ("状态文件损坏：{0}" -f $_.Exception.Message) -ForegroundColor Red
    exit 2
}

$now = Get-Date
if ($now -lt $close) {
    $left = $close - $now
    Write-Host ("窗口开放：{0} 关闭，剩余 {1:N1} 小时" -f $close.ToString('yyyy-MM-dd HH:mm'), $left.TotalHours) -ForegroundColor Green
    exit 0
}

Write-Host ("窗口已关闭：{0} 到期（现在 {1}）" -f $close.ToString('yyyy-MM-dd HH:mm'), $now.ToString('yyyy-MM-dd HH:mm')) -ForegroundColor Yellow
exit 1
