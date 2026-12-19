param([string]$File, [string]$Expected, [string]$Program)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$releases = if ($env:HERALDS_RELEASES) { $env:HERALDS_RELEASES } else { 'https://github.com/DanielSonnleitner/Heralds/releases/download' }
$version = $File -replace '^heralds-' -replace '-windows-x86_64\.exe$'
$draft = "$Program.$PID"
try {
    New-Item -ItemType Directory -Force (Split-Path $Program) | Out-Null
    (New-Object Net.WebClient).DownloadFile("$releases/v$version/$File", $draft)
    if ((Get-FileHash $draft -Algorithm SHA256).Hash -ne $Expected) { throw "refused $File, because its checksum is wrong." }
    Move-Item -Force $draft $Program
} catch {
    Remove-Item -Force $draft -ErrorAction SilentlyContinue
    # Another part of the plugin may have downloaded it at the same time.
    if (-not (Test-Path $Program)) { [Console]::Error.WriteLine("Heralds: $_"); exit 1 }
}
