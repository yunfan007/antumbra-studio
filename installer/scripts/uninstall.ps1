param(
    [string]$InstallDir = $PSScriptRoot,
    [switch]$Quiet
)

$ErrorActionPreference = 'Continue'

$product = 'Antumbra Studio'
$productKey = 'AntumbraStudio'

if (-not (Test-Path -LiteralPath $InstallDir)) { return }
$dir = (Resolve-Path -LiteralPath $InstallDir).Path
$bin = Join-Path $dir 'bin'

function Say([string]$msg) { if (-not $Quiet) { Write-Host $msg } }

Say "正在卸载 $product：$dir"

# 关掉可能还开着的 IDE，否则删不掉 exe
Get-Process -Name 'antumbra' -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$dir*" } | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 300

# 开始菜单
$startMenu = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\$product"
if (Test-Path -LiteralPath $startMenu) { Remove-Item -LiteralPath $startMenu -Recurse -Force -ErrorAction SilentlyContinue }

# 桌面快捷方式
$desktopLink = Join-Path ([Environment]::GetFolderPath('Desktop')) "$product.lnk"
if (Test-Path -LiteralPath $desktopLink) { Remove-Item -LiteralPath $desktopLink -Force -ErrorAction SilentlyContinue }

# 用户 PATH
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if ($userPath) {
    $parts = $userPath -split ';' | Where-Object { $_ -ne '' -and $_ -ne $bin }
    if (($parts -join ';') -ne $userPath) {
        [Environment]::SetEnvironmentVariable('Path', ($parts -join ';'), 'User')
        Say "已从用户 PATH 移除 $bin"
    }
}

# 卸载登记项
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$productKey"
if (Test-Path -LiteralPath $uninstallKey) {
    Remove-Item -LiteralPath $uninstallKey -Recurse -Force -ErrorAction SilentlyContinue
    Say "已移除卸载登记项"
}

Say "删除安装目录…"
# 脚本自己就在这个目录里，直接删会失败：交给一个延迟的 cmd。
$cmd = "timeout /t 2 >nul & rmdir /s /q `"$dir`""
Start-Process -FilePath $env:ComSpec -ArgumentList '/c', $cmd -WindowStyle Hidden

Say "$product 已卸载。"
