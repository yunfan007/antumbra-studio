param(
    [string]$InstallDir = $PSScriptRoot,
    [switch]$NoPath,
    [switch]$NoShortcuts
)

$ErrorActionPreference = 'Stop'

# 显示名带空格，注册表键与目录名不带（避免脚本里到处转义）
$product = 'Antumbra Studio'
$productKey = 'AntumbraStudio'
$version = '1.0.0'
$publisher = 'Yunfan Bai'

$dir = (Resolve-Path -LiteralPath $InstallDir).Path
$bin = Join-Path $dir 'bin'
$pnb = Join-Path $bin 'pnb.exe'
$kc = Join-Path $bin 'kc.exe'
$ide = Join-Path $bin 'antumbra.exe'
$uninstaller = Join-Path $dir 'uninstall.ps1'
$spec = Join-Path $dir 'docs\Penumbra-语言规范-v1.0.pdf'
$tutorial = Join-Path $dir 'docs\教程.md'

if (-not (Test-Path -LiteralPath $pnb)) { throw "安装目录里没有 bin\pnb.exe：$dir" }

if (-not $NoShortcuts) {
    $shell = New-Object -ComObject WScript.Shell

    function New-Link([string]$linkPath, [string]$target, [string]$arguments = '', [string]$icon = '') {
        $parent = Split-Path -Parent $linkPath
        if (-not (Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
        $sc = $shell.CreateShortcut($linkPath)
        $sc.TargetPath = $target
        if ($arguments) { $sc.Arguments = $arguments }
        if ($icon) { $sc.IconLocation = $icon }
        $sc.WorkingDirectory = Split-Path -Parent $target
        $sc.Description = "$product $version"
        $sc.Save()
    }

    $startMenu = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\$product"
    New-Link (Join-Path $startMenu "$product.lnk") $ide
    New-Link (Join-Path $startMenu "命令行 (pnb · Penumbra).lnk") $env:ComSpec "/k `"$pnb`" --help" $pnb
    if (Test-Path -LiteralPath $kc) {
        New-Link (Join-Path $startMenu "命令行 (kc · Krait).lnk") $env:ComSpec "/k `"$kc`" --help" $kc
    }
    if (Test-Path -LiteralPath $spec) {
        New-Link (Join-Path $startMenu "语言规范 v1.0.lnk") $spec
    }
    if (Test-Path -LiteralPath $tutorial) {
        New-Link (Join-Path $startMenu "新手教程.lnk") $tutorial
    }
    New-Link (Join-Path $startMenu "卸载 $product.lnk") (Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe') `
        "-NoProfile -ExecutionPolicy Bypass -File `"$uninstaller`"" $uninstaller

    $desktop = [Environment]::GetFolderPath('Desktop')
    New-Link (Join-Path $desktop "$product.lnk") $ide

    Write-Host "已创建开始菜单与桌面快捷方式"
}

if (-not $NoPath) {
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if ($null -eq $userPath) { $userPath = '' }
    $parts = $userPath -split ';' | Where-Object { $_ -ne '' }
    if ($parts -notcontains $bin) {
        $newPath = (@($parts) + $bin) -join ';'
        [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
        Write-Host "已把 $bin 加入用户 PATH（新开的终端生效）"
    } else {
        Write-Host "用户 PATH 里已经有 $bin"
    }
}

$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$productKey"
if (-not (Test-Path -LiteralPath $uninstallKey)) { New-Item -Path $uninstallKey -Force | Out-Null }
$ps = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$sizeKb = [int]((Get-ChildItem -LiteralPath $dir -Recurse -File | Measure-Object -Property Length -Sum).Sum / 1KB)

$values = @{
    DisplayName          = "$product $version"
    DisplayVersion       = $version
    Publisher            = $publisher
    InstallLocation      = $dir
    DisplayIcon          = $ide
    UninstallString      = "`"$ps`" -NoProfile -ExecutionPolicy Bypass -File `"$uninstaller`" -InstallDir `"$dir`""
    QuietUninstallString = "`"$ps`" -NoProfile -ExecutionPolicy Bypass -File `"$uninstaller`" -InstallDir `"$dir`" -Quiet"
    InstallDate          = (Get-Date).ToString('yyyyMMdd')
    EstimatedSize        = $sizeKb
    NoModify             = 1
    NoRepair             = 1
}
foreach ($name in $values.Keys) {
    $value = $values[$name]
    $type = 'String'
    if ($value -is [int]) { $type = 'DWord' }
    New-ItemProperty -Path $uninstallKey -Name $name -Value $value -PropertyType $type -Force | Out-Null
}

Write-Host "已注册卸载入口：设置 → 应用 → $product"
