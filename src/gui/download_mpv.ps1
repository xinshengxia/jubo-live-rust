$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
function Get-PlayerDigest($path) {
    $hash = [Security.Cryptography.SHA256]::Create()
    $stream = [IO.File]::OpenRead($path)
    try { [BitConverter]::ToString($hash.ComputeHash($stream)).Replace('-', '') }
    finally { $stream.Dispose(); $hash.Dispose() }
}
Add-Type -AssemblyName System.IO.Compression.FileSystem
$base = Join-Path $env:LOCALAPPDATA 'JuboLive/Players'
$dest = Join-Path $base 'mpv-43692afa'
$expected = '43692AFA32CA24956ABC2EA9C38B01A24EB0181628BBD7BFF10C63D93077C655'
if (Test-Path -LiteralPath $dest) {
    if ((Get-PlayerDigest (Join-Path $dest 'mpv.exe')) -ne $expected) { throw 'Unexpected mpv binary' }
    return
}
$stage = Join-Path $base ([Guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($stage)
$zip = Join-Path $stage 'package.zip'
try {
    $url = 'https://github.com/xinshengxia/jubo-live/releases/download/v1.2.13/jubo-live-1.2.13-win-x64-full.zip'
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $zip -TimeoutSec 150
    if ((Get-Item -LiteralPath $zip).Length -ne 82985547 -or
        (Get-PlayerDigest $zip) -ne '90D9A74F8404ED2EDBE959460EBA233232579AF83FA55F99FA4DBCDE378FA62C') { throw 'Archive mismatch' }
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        foreach ($name in 'bin/mpv/mpv.exe','licenses/mpv-Copyright.txt','licenses/mpv-LICENSE.GPL.txt','licenses/mpv-LICENSE.LGPL.txt','THIRD_PARTY_NOTICES.md') {
            $file = Join-Path $stage ([IO.Path]::GetFileName($name))
            [IO.Compression.ZipFileExtensions]::ExtractToFile($archive.GetEntry($name), $file)
        }
    } finally { $archive.Dispose() }
    Remove-Item -LiteralPath $zip
    if ((Get-PlayerDigest (Join-Path $stage 'mpv.exe')) -ne $expected) { throw 'Player mismatch' }
    [IO.Directory]::Move($stage, $dest)
} finally {
    if ((Split-Path $stage -Parent) -eq $base -and (Test-Path -LiteralPath $stage)) {
        Remove-Item -LiteralPath $stage -Recurse -Force
    }
}
