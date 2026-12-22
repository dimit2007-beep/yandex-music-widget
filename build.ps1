# Build the portable folder: build\YMMusicWidget
# Layout: one flat folder - executables, runtime icons and the autostart toggle.
# Everything is native Rust (Win32): no Electron, Node.js, npm or Rust is
# required on the target machine.
#
#   powershell -File build.ps1        # build the folder
#   powershell -File build.ps1 -Zip   # build and pack into a zip
param([switch]$Zip)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$out  = Join-Path $root 'build\YMMusicWidget'
$guiDir = Join-Path $root 'native\gui'
$widgetOut = Join-Path $root 'ym-widget.exe'
$clockOut  = Join-Path $root 'ym-clock.exe'

# 1) native executables (Rust): build when cargo is available, otherwise use
#    the prebuilt ym-widget.exe / ym-clock.exe next to this script. Both only
#    depend on system DLLs, so they run on a clean Windows.
$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) {
  $cargoExe = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
  if (Test-Path $cargoExe) { $cargo = $cargoExe }
}
$cargoPath = if ($cargo -is [string]) { $cargo } elseif ($cargo) { $cargo.Source } else { $null }
if ((Test-Path (Join-Path $guiDir 'Cargo.toml')) -and $cargoPath) {
  Push-Location $guiDir
  try {
    & $cargoPath build --release --bins
    $built = ($LASTEXITCODE -eq 0)
  } finally {
    Pop-Location
  }
  if ($built) {
    $bw = Join-Path $guiDir 'target\release\ym-widget.exe'
    $bc = Join-Path $guiDir 'target\release\ym-clock.exe'
    if ((Test-Path $bw) -and (Test-Path $bc)) {
      Copy-Item $bw $widgetOut -Force
      Copy-Item $bc $clockOut -Force
    }
  } else {
    Write-Warning 'cargo build failed (a C toolchain for the GNU target is required) - using prebuilt executables'
  }
}
if (-not (Test-Path $widgetOut) -or -not (Test-Path $clockOut)) {
  Write-Error "Missing native executables: $widgetOut / $clockOut (install Rust or provide prebuilt binaries)"
  exit 1
}

# clean build folder
if (Test-Path $out) { Remove-Item $out -Recurse -Force }
New-Item -ItemType Directory -Path $out -Force | Out-Null

# 2) executables and runtime assets (icons are loaded by the exes at runtime)
$mainExe  = Join-Path $out 'YMMusicWidget.exe'
$clockExe = Join-Path $out 'YMClock.exe'
Copy-Item $widgetOut $mainExe -Force
Copy-Item $clockOut  $clockExe -Force
Copy-Item (Join-Path $root 'icon.ico')  (Join-Path $out 'icon.ico')  -Force
Copy-Item (Join-Path $root 'clock.ico') (Join-Path $out 'clock.ico') -Force

# 3) icons and version info (rcedit in tools\; optional)
#    rcedit creates the version resource only when a numeric version is given.
$rcedit = Join-Path $root 'tools\rcedit-x64.exe'
$ver = '2.0.0.0'
$cargoToml = Join-Path $guiDir 'Cargo.toml'
if (Test-Path $cargoToml) {
  $m = Select-String -Path $cargoToml -Pattern '^\s*version\s*=\s*"([^"]+)"' | Select-Object -First 1
  if ($m) {
    $parts = @($m.Matches[0].Groups[1].Value.Split('.'))
    while ($parts.Count -lt 4) { $parts += '0' }
    $ver = ($parts | Select-Object -First 4) -join '.'
  }
}
if (Test-Path $rcedit) {
  & $rcedit $mainExe --set-icon (Join-Path $root 'icon.ico') `
    --set-version-string FileDescription 'Yandex Music Widget' `
    --set-version-string ProductName 'Yandex Music Widget' `
    --set-version-string CompanyName 'Yandex Music Widget' `
    --set-file-version $ver --set-product-version $ver
  if ($LASTEXITCODE -ne 0) { throw 'rcedit failed on YMMusicWidget.exe' }
  & $rcedit $clockExe --set-icon (Join-Path $root 'clock.ico') `
    --set-version-string FileDescription 'Yandex Music Widget - Clock' `
    --set-version-string ProductName 'Yandex Music Widget' `
    --set-version-string CompanyName 'Yandex Music Widget' `
    --set-file-version $ver --set-product-version $ver
  if ($LASTEXITCODE -ne 0) { throw 'rcedit failed on YMClock.exe' }
} else {
  Write-Warning 'rcedit not found (tools\rcedit-x64.exe) - executables keep the default icon'
}

# 4) autostart toggle (everything from templates\) -> root
Get-ChildItem (Join-Path $root 'templates') -File | ForEach-Object {
  Copy-Item $_.FullName (Join-Path $out $_.Name) -Force
}

# 5) .vbs -> UTF-16LE so WScript reads Cyrillic strings correctly on any locale
Get-ChildItem $out -Filter '*.vbs' | ForEach-Object {
  $t = [IO.File]::ReadAllText($_.FullName, [System.Text.UTF8Encoding]::new($false))
  [IO.File]::WriteAllText($_.FullName, $t, [System.Text.Encoding]::Unicode)
}

# 6) zip on request
if ($Zip) {
  $zipPath = Join-Path $root 'build\YMMusicWidget-portable.zip'
  if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
  Compress-Archive -Path (Join-Path $out '*') -DestinationPath $zipPath -Force
  Write-Host "OK: $zipPath"
}

Write-Host "OK: $out"
