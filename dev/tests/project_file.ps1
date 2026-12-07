$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$pnb = Join-Path $root "..\target\debug\pnb.exe"
if (!(Test-Path $pnb)) { throw "missing $pnb" }

Push-Location $root
try {
    & $pnb check --project Penumbra.pnbproj *> $null
    if ($LASTEXITCODE -ne 0) { throw "project check failed" }
    "ok   project check"

    & $pnb build --project Penumbra.pnbproj --config Release *> $null
    if ($LASTEXITCODE -ne 0) { throw "project build failed" }
    $exe = Join-Path $root "build\release\m14_syntax.exe"
    if (!(Test-Path $exe)) { throw "missing $exe" }
    "ok   project build -> build\release"

    $dis = & $pnb dis --project Penumbra.pnbproj 2>&1
    if ($LASTEXITCODE -ne 0 -or ($dis -join "`n") -notmatch "fn Main") {
        throw "project dis failed"
    }
    "ok   project dis"
} finally {
    Pop-Location
}


