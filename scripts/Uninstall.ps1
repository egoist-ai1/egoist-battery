[CmdletBinding(SupportsShouldProcess)]
param()

$ErrorActionPreference = 'Stop'
$installDir = [IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA 'Programs\EgoistBattery'))
$installedExe = Join-Path $installDir 'EgoistBattery.exe'

if (-not $PSCmdlet.ShouldProcess($installDir, 'Удалить Egoist Battery и его регистрацию')) {
    return
}

$instances = @(Get-Process -Name EgoistBattery -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $installedExe })
if ($instances.Count -gt 0 -and (Test-Path -LiteralPath $installedExe)) {
    $quit = Start-Process -FilePath $installedExe -ArgumentList '--quit' -WindowStyle Hidden -PassThru
    $null = $quit.WaitForExit(8000)
    foreach ($p in $instances) {
        if (-not $p.HasExited -and -not $p.WaitForExit(5000)) {
            $p.Kill()
        }
    }
}

$runKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Software\Microsoft\Windows\CurrentVersion\Run', $true)
if ($null -ne $runKey) {
    try {
        if ($runKey.GetValue('EgoistBattery', $null) -eq ('"' + $installedExe + '"')) {
            $runKey.DeleteValue('EgoistBattery', $false)
        }
    } finally {
        $runKey.Dispose()
    }
}

$uninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\EgoistBattery'
if (Test-Path -LiteralPath $uninstallKey) {
    Remove-Item -LiteralPath $uninstallKey -Recurse -Force
}

$shortcutDir = [IO.Path]::GetFullPath((Join-Path ([Environment]::GetFolderPath('Programs')) 'Egoist Battery'))
$programsRoot = [IO.Path]::GetFullPath([Environment]::GetFolderPath('Programs')) + [IO.Path]::DirectorySeparatorChar
if ($shortcutDir.StartsWith($programsRoot, [StringComparison]::OrdinalIgnoreCase) -and (Test-Path -LiteralPath $shortcutDir)) {
    Remove-Item -LiteralPath $shortcutDir -Recurse -Force
}

Set-Location -LiteralPath $env:TEMP
[Environment]::CurrentDirectory = $env:TEMP
if (Test-Path -LiteralPath $installDir) {
    Remove-Item -LiteralPath $installDir -Recurse -Force
}
