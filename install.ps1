# Optional bootstrap. The downloaded Rust executable owns the installation.
[CmdletBinding()]
param(
    [Alias("Dir")][string]$BinDir,
    [int]$Port,
    [switch]$Shortcut, [switch]$Service, [switch]$NoStart,
    [switch]$WithCodex, [switch]$WithClaude, [switch]$Open, [switch]$Force
)
$ErrorActionPreference = "Stop"
$version = 'v0.2.0'
if ($env:PROCESSOR_ARCHITECTURE -ne "AMD64" -and $env:PROCESSOR_ARCHITEW6432 -ne "AMD64") {
    throw "Use the 64-bit Windows build on x86_64."
}
$name = "arteliq-x86_64-pc-windows-msvc.exe"
$url = "https://github.com/MisterReds/arteliq/releases/download/$version/$name"
$tmp = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString())
$exe = Join-Path $tmp $name
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    Invoke-WebRequest -UseBasicParsing -Uri "$url.sha256" -OutFile "$exe.sha256"
    $expected = (Get-Content -LiteralPath "$exe.sha256" -Raw).Trim()
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $exe
    $digest = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
    if ($expected -ne "$digest  $name") { throw "Checksum mismatch" }
    $options = @("install")
    if ($BinDir) { $options += @("--bin-dir", $BinDir) }
    if ($PSBoundParameters.ContainsKey('Port')) { $options += @("--port", "$Port") }
    if ($Shortcut) { $options += "--shortcut" }
    if ($Service) { $options += "--service" }
    if ($NoStart) { $options += "--no-start" }
    if ($WithCodex) { $options += "--with-codex" }
    if ($WithClaude) { $options += "--with-claude" }
    if ($Open) { $options += "--open" }
    if ($Force) { $options += "--force" }
    & $exe @options
    if ($LASTEXITCODE -ne 0) { throw "Arteliq installation failed" }
} finally {
    foreach ($path in @("$exe.sha256", $exe, $tmp)) {
        if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path }
    }
}
