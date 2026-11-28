# Hosted runners are elevated administrators. Run both ends of the owner-only
# IPC as a real standard local account, not a restricted administrator token.
param(
    [Parameter(Mandatory = $true)][ValidateSet('Create', 'Run', 'Desktop', 'Cleanup')][string]$Action,
    [string]$Directory
)
$ErrorActionPreference = 'Stop'

switch ($Action) {
    'Create' {
        $name = 'NoliSmoke' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
        $scratch = Join-Path $env:SystemDrive $name
        $credentialFile = Join-Path $env:RUNNER_TEMP "$name.credential.xml"
        # Persist cleanup identifiers before creating anything; never persist or print the plaintext password.
        "NOLI_SMOKE_USER=$name" >> $env:GITHUB_ENV
        "NOLI_SMOKE_ROOT=$scratch" >> $env:GITHUB_ENV
        "NOLI_SMOKE_CREDENTIAL=$credentialFile" >> $env:GITHUB_ENV
        $password = ConvertTo-SecureString ([Guid]::NewGuid().ToString('N') + '!aA9') -AsPlainText -Force
        $user = New-LocalUser -Name $name -Password $password -AccountNeverExpires
        Add-LocalGroupMember -SID 'S-1-5-32-545' -Member $user
        New-Item -ItemType Directory -Path $scratch | Out-Null
        & icacls $scratch /inheritance:r /grant:r "*$($user.SID.Value):(OI)(CI)F" '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'Cannot grant smoke account its scratch directory' }
        # Export-Clixml encrypts SecureString with the runner user's Windows DPAPI key.
        [PSCredential]::new("$env:COMPUTERNAME\$name", $password) | Export-Clixml -Path $credentialFile
    }
    'Run' {
        if (-not $Directory) { throw 'Run requires -Directory with staged or extracted server files' }
        $scratch = $env:NOLI_SMOKE_ROOT
        $credential = Import-Clixml -Path $env:NOLI_SMOKE_CREDENTIAL
        # Copy only the smoke and its exact native inputs into the private, short scratch path.
        # No broad checkout or runner-temp access is granted to the disposable account.
        Copy-Item -LiteralPath (Resolve-Path $Directory).Path -Destination "$scratch/servers" -Recurse
        Copy-Item -LiteralPath "$PSScriptRoot/smoke-windows-mesh.py" -Destination "$scratch/smoke.py"
        @{ python = (Get-Command python).Source; scratch = $scratch } | ConvertTo-Json | Set-Content "$scratch/config.json"
        @'
$ErrorActionPreference = 'Stop'
$c = Get-Content "$PSScriptRoot/config.json" -Raw | ConvertFrom-Json
$env:TEMP = $c.scratch
$env:TMP = $c.scratch
Set-Location $c.scratch
& $c.python "$($c.scratch)/smoke.py" "$($c.scratch)/servers"
exit $LASTEXITCODE
'@ | Set-Content "$scratch/run.ps1"
        Start-Service seclogon
        $process = Start-Process powershell.exe -Credential $credential -LoadUserProfile -Wait -PassThru -WorkingDirectory $scratch -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "$scratch/run.ps1") -RedirectStandardOutput "$scratch/stdout.log" -RedirectStandardError "$scratch/stderr.log"
        Get-Content "$scratch/stdout.log"
        Get-Content "$scratch/stderr.log"
        if ($process.ExitCode -ne 0) { throw "Standard-user mesh smoke exited $($process.ExitCode)" }
    }
    'Desktop' {
        $scratch = $env:NOLI_SMOKE_ROOT
        $credential = Import-Clixml -Path $env:NOLI_SMOKE_CREDENTIAL
        $installers = @(Get-ChildItem "$Directory/*.exe")
        if ($installers.Count -ne 1) { throw 'Expected exactly one NSIS installer' }
        Copy-Item $installers[0].FullName "$scratch/installer.exe"
        Copy-Item (Get-Command bun).Source "$scratch/bun.exe"
        Copy-Item "$PSScriptRoot/smoke-windows-desktop.ts" "$scratch/smoke.ts"
        # LoadUserProfile does not create Explorer's AppData folders on a fresh CI account.
        # Create the real known-folder locations as that user before Tauri asks Windows for them.
        @'
$ErrorActionPreference = 'Stop'
$profileRoot = Join-Path $env:SystemDrive "Users/$env:NOLI_SMOKE_USER"
New-Item -ItemType Directory -Force "$profileRoot/AppData/Roaming", "$profileRoot/AppData/Local" | Out-Null
$env:USERPROFILE = $profileRoot
$env:APPDATA = "$profileRoot/AppData/Roaming"
$env:LOCALAPPDATA = "$profileRoot/AppData/Local"
Set-Location $PSScriptRoot
& "$PSScriptRoot/bun.exe" run "$PSScriptRoot/smoke.ts" "$PSScriptRoot/installer.exe"
exit $LASTEXITCODE
'@ | Set-Content "$scratch/desktop.ps1"
        Start-Service seclogon
        $process = Start-Process powershell.exe -Credential $credential -LoadUserProfile -PassThru -WorkingDirectory $scratch -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "$scratch/desktop.ps1") -RedirectStandardOutput "$scratch/stdout.log" -RedirectStandardError "$scratch/stderr.log"
        if (-not $process.WaitForExit(240000)) {
            taskkill.exe /PID $process.Id /T /F
            throw 'Desktop smoke exceeded 240 seconds'
        }
        Get-Content "$scratch/stdout.log"
        Get-Content "$scratch/stderr.log"
        if ($process.ExitCode -ne 0) { throw "Desktop smoke exited $($process.ExitCode)" }
    }
    'Cleanup' {
        try {
            if ($env:NOLI_SMOKE_USER -and (Get-LocalUser -Name $env:NOLI_SMOKE_USER -ErrorAction SilentlyContinue)) {
                $sid = (Get-LocalUser -Name $env:NOLI_SMOKE_USER).SID.Value
                Get-CimInstance Win32_UserProfile -Filter "SID='$sid'" | Remove-CimInstance
                Remove-LocalUser -Name $env:NOLI_SMOKE_USER
            }
        } finally {
            if ($env:NOLI_SMOKE_CREDENTIAL -and (Test-Path $env:NOLI_SMOKE_CREDENTIAL)) {
                Remove-Item -LiteralPath $env:NOLI_SMOKE_CREDENTIAL -Force
            }
            if ($env:NOLI_SMOKE_ROOT -and (Test-Path $env:NOLI_SMOKE_ROOT)) {
                Remove-Item -LiteralPath $env:NOLI_SMOKE_ROOT -Recurse -Force
            }
        }
    }
}
