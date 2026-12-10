# Signing and manifest construction run as the runner; only the isolated
# installer/UI harness crosses into the existing disposable standard account.
param([Parameter(Mandatory = $true)][string]$Config)
$ErrorActionPreference = 'Stop'
$scratch = Join-Path $env:NOLI_SMOKE_ROOT 'update'
$credential = Import-Clixml -Path $env:NOLI_SMOKE_CREDENTIAL
$c = Get-Content -LiteralPath $Config -Raw | ConvertFrom-Json
New-Item -ItemType Directory -Path $scratch | Out-Null
try {
    $old = Join-Path $scratch ([IO.Path]::GetFileName($c.old))
    Copy-Item -LiteralPath $c.old -Destination $old
    Copy-Item -LiteralPath (Get-Command bun.exe).Source -Destination "$scratch/bun.exe"
    Copy-Item -LiteralPath "$PSScriptRoot/../../app/scripts/qualify-native-desktop-update.ts" -Destination "$scratch/qualify.ts"
    @{
        old = $old
        origin = $c.origin
        publicKey = $c.publicKey
        version = $c.version
        git = (Get-Command git.exe).Source
        user = $env:NOLI_SMOKE_USER
    } | ConvertTo-Json | Set-Content -Encoding utf8 "$scratch/config.json"
    @'
$ErrorActionPreference = 'Stop'
$c = Get-Content "$PSScriptRoot/config.json" -Raw | ConvertFrom-Json
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
if ($identity.Name -ine "$env:COMPUTERNAME\$($c.user)" -or [Security.Principal.WindowsPrincipal]::new($identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Qualification must run as the disposable standard user'
}
# Like the desktop smoke, initialize the loaded profile's known folders before Tauri starts.
$profileRoot = Join-Path $env:SystemDrive "Users\$($c.user)"
New-Item -ItemType Directory -Force "$profileRoot\AppData\Roaming", "$profileRoot\AppData\Local" | Out-Null
$env:USERPROFILE = $profileRoot
$env:APPDATA = [Environment]::GetFolderPath('ApplicationData')
$env:LOCALAPPDATA = [Environment]::GetFolderPath('LocalApplicationData')
if ($env:APPDATA -ine "$profileRoot\AppData\Roaming" -or $env:LOCALAPPDATA -ine "$profileRoot\AppData\Local") {
    throw 'Windows did not resolve AppData under the disposable user profile'
}
$env:TEMP = $PSScriptRoot
$env:TMP = $PSScriptRoot
Set-Location $PSScriptRoot
& "$PSScriptRoot/bun.exe" "$PSScriptRoot/qualify.ts" --windows-user-config "$PSScriptRoot/config.json"
exit $LASTEXITCODE
'@ | Set-Content "$scratch/run.ps1"
    Start-Service seclogon
    $process = Start-Process powershell.exe -Credential $credential -LoadUserProfile -PassThru -WorkingDirectory $scratch -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "$scratch/run.ps1") -RedirectStandardOutput "$scratch/stdout.log" -RedirectStandardError "$scratch/stderr.log"
    # Above the sum of the harness's own sequential phase limits (about 1,100 s).
    $exited = $process.WaitForExit(1800000)
    if (-not $exited) { taskkill.exe /PID $process.Id /T /F }
    Get-Content "$scratch/stdout.log"
    Get-Content "$scratch/stderr.log"
    if (-not $exited) { throw 'Standard-user update qualification exceeded 1800 seconds' }
    if ($process.ExitCode -ne 0) { throw "Standard-user update qualification exited $($process.ExitCode)" }
} finally {
    Remove-Item -LiteralPath $scratch -Recurse -Force
}
