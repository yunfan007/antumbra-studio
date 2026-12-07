# 通过 IDE 命令总线发一条请求，等应答，打印 JSON。
# 用法：pwsh -File dev\tools\ide-bus.ps1 -Cmd ui.state
#       pwsh -File dev\tools\ide-bus.ps1 -Cmd project.open -Json '{"path":"krait\\dev\\proj\\demo.kproj"}'
# 前提：IDE 在带 Authorization 的内部环境里运行（总线只在那种环境下开机）。
param(
    [Parameter(Mandatory = $true)][string]$Cmd,
    [string]$Json = '{}',
    [int]$TimeoutSec = 60
)

$ErrorActionPreference = 'Stop'
$bus = Join-Path $env:LOCALAPPDATA 'Penumbra\bus'
if (-not (Test-Path -LiteralPath $bus)) { New-Item -ItemType Directory -Force -Path $bus | Out-Null }

$id = "s{0}" -f (Get-Random -Minimum 100000 -Maximum 999999)
$request = [ordered]@{ id = $id; cmd = $Cmd; args = ($Json | ConvertFrom-Json) } | ConvertTo-Json -Depth 10 -Compress
Set-Content -LiteralPath (Join-Path $bus "req-$id.json") -Value $request -Encoding UTF8

$reply = Join-Path $bus "res-$id.json"
$deadline = (Get-Date).AddSeconds($TimeoutSec)
while ((Get-Date) -lt $deadline) {
    if (Test-Path -LiteralPath $reply) {
        $text = Get-Content -LiteralPath $reply -Raw -Encoding UTF8
        Remove-Item -LiteralPath $reply -Force
        $text
        exit 0
    }
    Start-Sleep -Milliseconds 100
}
# 总线没开机时请求文件会一直躺着，超时就把自己这条收走。
Remove-Item -LiteralPath (Join-Path $bus "req-$id.json") -Force -ErrorAction SilentlyContinue
[pscustomobject]@{ ok = $false; data = @{ code = 'CLIENT_TIMEOUT'; message = "没等到 $Cmd 的应答" } } |
    ConvertTo-Json -Depth 6
exit 2
