# Facula 缺陷复现脚手架：退出码 1 表示缺陷仍在（修前必现），0 表示已修好。
# 用法：pwsh -NoProfile -File repro.ps1 -Case id
param(
    [Parameter(Mandatory = $true)][ValidateSet('id')][string]$Case,
    [string]$Exe = (Join-Path $PSScriptRoot '..\..\..\target\debug\facula.exe')
)
$ErrorActionPreference = 'Continue'
if (-not (Test-Path -LiteralPath $Exe)) { throw "找不到 $Exe：先在 apps\facula 里 cargo build" }
$root = Join-Path $env:TEMP ('facula-repro-' + (Get-Random))
New-Item -ItemType Directory -Force $root | Out-Null
$root = (Get-Item -LiteralPath $root).FullName

$exit = 0
switch ($Case) {
    'id' {
        # BUG-02：同一秒内只剩 T-0001 与 T-0003 两份快照，save 不能生成已存在的 id
        $r = Join-Path $root 'repo'
        New-Item -ItemType Directory -Force $r | Out-Null
        Push-Location $r
        & $Exe init *> $null
        Set-Content a.txt "alpha`nbeta`n"
        & $Exe save -m one *> $null
        Pop-Location
        $snaps = Join-Path $r '.facula/snapshots'
        $one = Get-ChildItem $snaps -Filter '*.snap' | Select-Object -First 1
        $t = (Get-Date).AddSeconds(1).ToString('yyyyMMddHHmmss')
        Copy-Item $one.FullName (Join-Path $snaps "$t-0001.snap") -Force
        Copy-Item $one.FullName (Join-Path $snaps "$t-0003.snap") -Force
        Remove-Item $one.FullName -Force          # 让"条目数"小于"最大序号"，缺陷才会现形
        $before = (Get-FileHash (Join-Path $snaps "$t-0003.snap") -Algorithm SHA256).Hash
        while ((Get-Date).ToString('yyyyMMddHHmmss') -lt $t) { Start-Sleep -Milliseconds 20 }
        Push-Location $r
        $out = & $Exe save -m two 2>&1 | Out-String
        Pop-Location
        $after = (Get-FileHash (Join-Path $snaps "$t-0003.snap") -Algorithm SHA256).Hash
        $newId = ([regex]::Match($out, '\d{14}-\d{4}')).Value
        if ($before -ne $after) {
            "缺陷仍在：新的 save 覆盖了已存在的 $t-0003.snap（输出 id=$newId）"
            $exit = 1
        } elseif ($newId -eq "$t-0003") {
            "缺陷仍在：新快照 id 与已有快照重号 $newId"
            $exit = 1
        } else {
            "已修：新快照 id=$newId，$t-0003.snap 字节未变"
            $exit = 0
        }
        break
    }
}

Set-Location $env:TEMP
Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
exit $exit
