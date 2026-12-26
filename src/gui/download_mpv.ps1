$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$base = Join-Path $env:LOCALAPPDATA 'JuboLive/Players'
$work = $env:JUBO_MPV_STAGE
$tag = '20261210'
$asset = 'mpv-x86_64-20261210-git-afd386480c.7z'
$size = 34578079
$digest = 'f91b579ecbbf620c7dcd4de100e5a79589fb5ea224e9d2e95c78c792d5eea63a'
$expected = '96339a3869bdbaeb4dde87bd38bada73dfdd7ac36a9b8b3139a27d947e5dc1f0'
function Get-PlayerDigest($path) {
    $hash = [Security.Cryptography.SHA256]::Create()
    $stream = [IO.File]::OpenRead($path)
    try { [BitConverter]::ToString($hash.ComputeHash($stream)).Replace('-', '') }
    finally { $stream.Dispose(); $hash.Dispose() }
}
# A daily release may have only logs, other architectures or x86_64-v3.
# Choose a stable plain x64 asset, retaining the pinned build on API failure.
$releases = $null
try {
    $releases = Invoke-RestMethod -Uri 'https://api.github.com/repos/shinchiro/mpv-winbuild-cmake/releases?per_page=30' -UserAgent 'JuboLive-PlayerSetup' -TimeoutSec 10 -MaximumRedirection 0
} catch { Write-Verbose 'Using the bundled Release metadata' }
foreach ($release in ($releases | Sort-Object tag_name -Descending)) {
    $candidate = [string]$release.tag_name
    if ($release.draft -or $release.prerelease -or $candidate -cnotmatch '^[0-9]{8}\z' -or
        [int]$candidate -le [int]$tag) { continue }
    $available = @($release.assets | Where-Object {
        $_.name -cmatch ('^mpv-x86_64-' + $candidate + '-git-[0-9a-f]{7,40}\.7z\z')
    })
    if (!$available.Count) { continue }
    # Missing x64 is expected. An ambiguous or unverifiable x64 is an error.
    if ($available.Count -ne 1 -or $available[0].digest -cnotmatch '^sha256:[0-9a-f]{64}\z') { exit 22 }
    $size = [long]$available[0].size
    if ($size -lt 1MB -or $size -gt 128MB) { exit 22 }
    $tag = $candidate
    $asset = $available[0].name
    $digest = $available[0].digest.Substring(7)
    $expected = $null
    break
}
$prefix = 'mpv-' + $tag + '-' + $digest.Substring(0,8)
$cache = @(Get-ChildItem -LiteralPath $base -Directory -Filter 'mpv-*')
foreach ($dir in $cache) {
    if ($dir.Name -cmatch '^mpv-([0-9]{8})-[a-f0-9]{8}(-[a-f0-9]{32})?$' -and [int]$Matches[1] -gt [int]$tag) { exit 24 }
}
function Select-Player($directory) {
    if ($directory.Name -cnotmatch ('^' + $prefix + '(-[a-f0-9]{32})?$') -or
        ($directory.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return $false }
    try {
        $file = Get-Item -LiteralPath (Join-Path $directory.FullName 'mpv.exe')
        if ($file.PSIsContainer -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            (Get-PlayerDigest $file.FullName) -ne $expected) { return $false }
    } catch { return $false }
    [IO.File]::WriteAllText((Join-Path $work 'ready'),$directory.Name)
    return $true
}
if ($expected) {
    if ($env:JUBO_MPV_CURRENT -and [IO.File]::Exists($env:JUBO_MPV_CURRENT)) {
        try {
            if ((Get-PlayerDigest $env:JUBO_MPV_CURRENT) -eq $expected) {
                [IO.File]::WriteAllText((Join-Path $work 'ready'),'current')
                return
            }
        } catch { Write-Verbose 'Current player is inaccessible' }
    }
    foreach ($dir in $cache) { if (Select-Player $dir) { return } }
}
$archive = Join-Path $work 'package.7z'
[IO.File]::WriteAllText((Join-Path $work 'size'),[string]$size)
$url = 'https://github.com/shinchiro/mpv-winbuild-cmake/releases/download/' + $tag + '/' + $asset
$request = [Net.HttpWebRequest]::Create($url)
$request.Timeout = 30000
$request.ReadWriteTimeout = 30000
$request.UserAgent = 'JuboLive-PlayerSetup'
try { $response = $request.GetResponse() } catch { exit 21 }
try {
    if ($response.ContentLength -ge 0 -and $response.ContentLength -ne $size) { exit 22 }
    $inputStream = $response.GetResponseStream()
    $outputStream = [IO.File]::Open($archive,'CreateNew','Write','Read')
    try {
        $buffer = New-Object byte[] 65536
        while ($true) {
            try { $n = $inputStream.Read($buffer,0,$buffer.Length) } catch { exit 21 }
            if (!$n) { break }
            if ($outputStream.Length + $n -gt $size) { exit 22 }
            $outputStream.Write($buffer,0,$n)
        }
    } finally { $outputStream.Dispose() }
} finally { $response.Dispose() }
if ((Get-Item -LiteralPath $archive).Length -ne $size -or (Get-PlayerDigest $archive) -ne $digest) { exit 22 }
$stage = Join-Path $work 'payload'
[void][IO.Directory]::CreateDirectory($stage)
$tar = Join-Path ([Environment]::SystemDirectory) 'tar.exe'
if (![IO.File]::Exists($tar)) { exit 23 }
& $tar -xf $archive -C $stage mpv.exe
if ($LASTEXITCODE) { exit 23 }
$file = Get-Item -LiteralPath (Join-Path $stage 'mpv.exe')
if ($file.PSIsContainer -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) { exit 22 }
$actual = Get-PlayerDigest $file.FullName
if ($expected -and $actual -ne $expected) { exit 22 }
$expected = $actual
foreach ($dir in $cache) { if (Select-Player $dir) { return } }
$dest = Join-Path $base $prefix
try { [IO.Directory]::Move($stage, $dest) }
catch {
    if (!(Test-Path -LiteralPath $dest)) { throw }
    if (Select-Player (Get-Item -LiteralPath $dest)) { return }
    $dest = Join-Path $base ($prefix + '-' + [guid]::NewGuid().ToString('N'))
    [IO.Directory]::Move($stage, $dest)
}
if (!(Select-Player (Get-Item -LiteralPath $dest))) { exit 22 }
