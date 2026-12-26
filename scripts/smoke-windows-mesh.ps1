# Checks that Noli Mesh answers on Windows. Hosted runners are elevated and the Mesh helper refuses
# that, so this unpacks the headless archive for a disposable standard account, serves Noli as that
# account and asks for the Mesh status over the helper's named pipe, as Mesh Core's own smoke does.
param([Parameter(Mandatory = $true)][string]$Archive)
$ErrorActionPreference = 'Stop'
$name = 'NoliSmoke' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
$password = ConvertTo-SecureString ([Guid]::NewGuid().ToString('N') + '!aA9') -AsPlainText -Force
$scratch = Join-Path $env:SystemDrive $name
$user = New-LocalUser -Name $name -Password $password -AccountNeverExpires
try {
    Add-LocalGroupMember -SID 'S-1-5-32-545' -Member $user
    New-Item -ItemType Directory -Path $scratch | Out-Null
    & "$env:SystemRoot\System32\icacls.exe" $scratch /inheritance:r /grant:r "*$($user.SID.Value):(OI)(CI)F" '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Cannot give the smoke account its scratch directory' }
    & "$env:SystemRoot\System32\tar.exe" -xf (Resolve-Path $Archive).Path -C $scratch
    if ($LASTEXITCODE -ne 0) { throw 'Cannot unpack the archive' }
    @'
$ErrorActionPreference = 'Continue'
$env:TEMP = $PSScriptRoot
$env:TMP = $PSScriptRoot
$env:NOLI_HOME = "$PSScriptRoot\home"
$noli = (Get-ChildItem "$PSScriptRoot\noli-*\noli.exe").FullName
$server = Start-Process $noli -ArgumentList 'serve', '--no-browser', '--port', '47811' -PassThru -WindowStyle Hidden -RedirectStandardOutput "$PSScriptRoot\serve.log" -RedirectStandardError "$PSScriptRoot\serve.err.log"
try {
    for ($attempt = 0; $attempt -lt 60 -and -not $server.HasExited; $attempt++) {
        $status = (& $noli mesh status 2>&1 | Out-String).Trim()
        # A new home has Mesh off; only the running helper can say so.
        if ($LASTEXITCODE -eq 0 -and $status.StartsWith('Noli Mesh is off.')) {
            Write-Output "The Mesh helper answered over its pipe: $status"
            exit 0
        }
        Start-Sleep -Seconds 1
    }
    Write-Output "Last status: $status"
    Get-Content "$PSScriptRoot\serve.log", "$PSScriptRoot\serve.err.log"
    Get-ChildItem "$PSScriptRoot\home\userdata\mesh*" -Recurse | ForEach-Object { & "$env:SystemRoot\System32\icacls.exe" $_.FullName }
    exit 1
} finally {
    if (-not $server.HasExited) { Stop-Process -Id $server.Id -Force }
}
'@ | Set-Content -Encoding Ascii "$scratch\run.ps1"
    Start-Service seclogon
    $credential = [PSCredential]::new("$env:COMPUTERNAME\$name", $password)
    $process = Start-Process powershell.exe -Credential $credential -LoadUserProfile -Wait -PassThru -WorkingDirectory $scratch -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "$scratch\run.ps1" -RedirectStandardOutput "$scratch\stdout.log" -RedirectStandardError "$scratch\stderr.log"
    Get-Content "$scratch\stdout.log", "$scratch\stderr.log"
    if ($process.ExitCode -ne 0) { throw "The Mesh check exited $($process.ExitCode)" }
} finally {
    Remove-LocalUser -Name $name
    Remove-Item -Recurse -Force $scratch -ErrorAction SilentlyContinue
}
