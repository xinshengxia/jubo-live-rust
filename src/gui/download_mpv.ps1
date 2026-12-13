$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
function Get-PlayerDigest($path) {
    $hash = [Security.Cryptography.SHA256]::Create()
    $stream = [IO.File]::OpenRead($path)
    try { [BitConverter]::ToString($hash.ComputeHash($stream)).Replace('-', '') }
    finally { $stream.Dispose(); $hash.Dispose() }
}
$base = Join-Path $env:LOCALAPPDATA 'JuboLive/Players'
$work = $env:JUBO_MPV_STAGE
$prefix = 'mpv-43692afa'
$expected = '43692AFA32CA24956ABC2EA9C38B01A24EB0181628BBD7BFF10C63D93077C655'
$members = 'bin/mpv/mpv.exe','licenses/mpv-Copyright.txt','licenses/mpv-LICENSE.GPL.txt','licenses/mpv-LICENSE.LGPL.txt','THIRD_PARTY_NOTICES.md'
function Select-Player($directory) {
    if ($directory.Name -cnotmatch '^mpv-43692afa(-[a-f0-9]{32})?$' -or
        ($directory.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return $false }
    try {
        foreach ($item in $members) {
            $file = Get-Item -LiteralPath (Join-Path $directory.FullName ([IO.Path]::GetFileName($item)))
            if ($file.PSIsContainer -or !$file.Length -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return $false }
        }
        if ((Get-PlayerDigest (Join-Path $directory.FullName 'mpv.exe')) -ne $expected) { return $false }
    } catch { return $false }
    [IO.File]::WriteAllText((Join-Path $work 'ready'),$directory.Name)
    return $true
}
foreach ($dir in Get-ChildItem -LiteralPath $base -Directory -Filter 'mpv-43692afa*') {
    if (Select-Player $dir) { return }
}
$zip = Join-Path $work 'package.zip'
$url = 'https://github.com/xinshengxia/jubo-live/releases/download/v1.2.13/jubo-live-1.2.13-win-x64-full.zip'
$size = 82985547
$request = [Net.HttpWebRequest]::Create($url)
$request.Timeout = 30000
$request.ReadWriteTimeout = 30000
$request.UserAgent = 'JuboLive-PlayerSetup'
try { $response = $request.GetResponse() } catch { exit 21 }
try {
    if ($response.ContentLength -ge 0 -and $response.ContentLength -ne $size) { exit 22 }
    $inputStream = $response.GetResponseStream()
    $outputStream = [IO.File]::Open($zip,'CreateNew','Write','Read')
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
if ((Get-Item -LiteralPath $zip).Length -ne $size -or
    (Get-PlayerDigest $zip) -ne '90D9A74F8404ED2EDBE959460EBA233232579AF83FA55F99FA4DBCDE378FA62C') { exit 22 }
Add-Type -AssemblyName System.IO.Compression.FileSystem
$stage = Join-Path $work 'payload'
[void][IO.Directory]::CreateDirectory($stage)
$archive = [IO.Compression.ZipFile]::OpenRead($zip)
try {
    foreach ($name in $members) {
        $file = Join-Path $stage ([IO.Path]::GetFileName($name))
        [IO.Compression.ZipFileExtensions]::ExtractToFile($archive.GetEntry($name), $file)
    }
} finally { $archive.Dispose() }
if ((Get-PlayerDigest (Join-Path $stage 'mpv.exe')) -ne $expected) { exit 22 }
$dest = Join-Path $base $prefix
try { [IO.Directory]::Move($stage, $dest) }
catch {
    # A concurrent installer may have finished first. Never replace a user's existing directory.
    if (!(Test-Path -LiteralPath $dest)) { throw }
    if (Select-Player (Get-Item -LiteralPath $dest)) { return }
    $dest = Join-Path $base ($prefix + '-' + [guid]::NewGuid().ToString('N'))
    [IO.Directory]::Move($stage, $dest)
}
if (!(Select-Player (Get-Item -LiteralPath $dest))) { exit 22 }
