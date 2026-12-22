# Dev launcher for the native Rust widget and clock.
# Repeated launches do nothing (the apps themselves are single-instance).
#
#   .\start.ps1              # widget + clock
#   .\start.ps1 -Only widget # widget only
#   .\start.ps1 -Only clock  # clock only
#   .\start.ps1 -Stop        # stop both
param(
  [switch]$Stop,
  [ValidateSet('widget', 'clock')]
  [string]$Only = ''
)

$ErrorActionPreference = 'SilentlyContinue'
$dir = Split-Path -Parent $MyInvocation.MyCommand.Path
$rel = Join-Path $dir 'native\gui\target\release'
$widget = Join-Path $rel 'ym-widget.exe'
if (-not (Test-Path $widget)) { $widget = Join-Path $dir 'ym-widget.exe' }
$clock = Join-Path $rel 'ym-clock.exe'
if (-not (Test-Path $clock)) { $clock = Join-Path $dir 'ym-clock.exe' }

function Running([string]$path) {
  $name = [IO.Path]::GetFileNameWithoutExtension($path)
  @(Get-Process -Name $name -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -eq $path }).Count -gt 0
}

if ($Stop) {
  foreach ($p in @($widget, $clock)) {
    $name = [IO.Path]::GetFileNameWithoutExtension($p)
    Get-Process -Name $name -ErrorAction SilentlyContinue |
      Where-Object { $_.Path -eq $p } |
      ForEach-Object { Stop-Process -Id $_.Id -Force }
  }
  exit
}

if (($Only -eq '' -or $Only -eq 'widget') -and -not (Running $widget)) {
  Start-Process -FilePath $widget -WorkingDirectory (Split-Path -Parent $widget) | Out-Null
}
if (($Only -eq '' -or $Only -eq 'clock') -and -not (Running $clock)) {
  Start-Process -FilePath $clock -WorkingDirectory (Split-Path -Parent $clock) | Out-Null
}
