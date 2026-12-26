param([Parameter(Mandatory)][string]$Workspace,[string]$Source)
$ErrorActionPreference='Stop'
if(!$Source){$Source=Split-Path -Parent $PSScriptRoot}
if(Test-Path -LiteralPath $Workspace){throw 'New fixture directory required'}
[IO.Directory]::CreateDirectory($Workspace)|Out-Null
$Product='cs';$variant='lite';$devLayout=$false;$exeName='看直播.exe'
$code=Join-Path $Workspace 'code'
Copy-Item -LiteralPath (Join-Path $Source 'assets/updater') -Destination $code -Recurse
. (Join-Path $code 'Core.ps1')
. (Join-Path $code 'Install.ps1')
Add-Type -AssemblyName System.IO.Compression.FileSystem
& {
    $localCatalog=Join-Path $Workspace 'test-size.json'
    [IO.File]::WriteAllBytes($localCatalog,(New-Object byte[] 65537))
    $rejected=$false
    try { Read-OfflineUpdateCatalog $localCatalog } catch { $rejected=$_.Exception.Message -match '签名清单过大' }
    if(!$rejected){throw 'Oversized local catalog accepted'}
    [IO.File]::WriteAllText($localCatalog,'{}',[Text.Encoding]::UTF8)
    if((Read-OfflineUpdateCatalog $localCatalog) -cne '{}'){throw 'Local catalog with UTF-8 BOM not readable'}
}
# The catalog may have advanced while the confirmation dialog was open.
& {
    function Get-Catalog { [pscustomobject]@{version='2.0.1'} }
    $expected=$env:JUBO_UPDATE_EXPECTED_VERSION
    $offline=$env:JUBO_UPDATE_OFFLINE_CATALOG
    try {
        $currentVersion='1.0.0'
        $env:JUBO_UPDATE_OFFLINE_CATALOG=$null
        $env:JUBO_UPDATE_EXPECTED_VERSION='2.0.0'
        $rejected=$false
        try { Apply-Update } catch { $rejected=$_.Exception.Message -match '可用版本已改变' }
        if(!$rejected){throw 'Installer accepted a different release than the one confirmed'}
    } finally {
        $env:JUBO_UPDATE_EXPECTED_VERSION=$expected
        $env:JUBO_UPDATE_OFFLINE_CATALOG=$offline
    }
}
$fixture=Join-Path $Workspace 'fixture'
[IO.Directory]::CreateDirectory("$fixture/assets/updater")|Out-Null
[IO.File]::WriteAllText("$fixture/看直播.exe",'fixture replacement')
[IO.File]::WriteAllText("$fixture/assets/updater/Start-Update.ps1",'# synthetic input')
$rows=@(foreach($f in Get-ChildItem -LiteralPath $fixture -File -Recurse){
    @{path=$f.FullName.Substring($fixture.Length+1).Replace('\','/');size=$f.Length;sha256=(Get-FileHash $f.FullName).Hash}
})
Write-AtomicText "$fixture/manifest.json" (@{releaseVersion='1.0.1';variant='lite';artifacts=$rows}|ConvertTo-Json -Depth 4)
$zip="$Workspace/jubo-live-1.0.1-win-x64-lite.zip"
function New-FixtureZip([string]$Root,[string]$Zip){
    $stream=[IO.File]::Open($Zip,'CreateNew','Write','None')
    $archive=[IO.Compression.ZipArchive]::new($stream,[IO.Compression.ZipArchiveMode]::Create)
    try{foreach($file in Get-ChildItem -LiteralPath $Root -File -Recurse){
        $relative=$file.FullName.Substring($Root.Length+1).Replace('\','/')
        $entry=$archive.CreateEntry($relative)
        $out=$entry.Open();$src=$file.OpenRead()
        try{$src.CopyTo($out)}finally{$src.Dispose();$out.Dispose()}
    }}finally{$archive.Dispose();$stream.Dispose()}
}
New-FixtureZip $fixture $zip
$asset=@{name=[IO.Path]::GetFileName($zip);size=(Get-Item $zip).Length;sha256=(Get-FileHash $zip).Hash}
$second=$asset.Clone();$second.name='jubo-live-1.0.1-win-x64-full.zip'
$record=@{product='cs';version='1.0.1';schema=1;assets=@($asset,$second)}
$bytes=[Text.Encoding]::UTF8.GetBytes(($record|ConvertTo-Json -Compress -Depth 5))
$rsa=[Security.Cryptography.RSACryptoServiceProvider]::new(2048,[Security.Cryptography.CspParameters]::new(24));$rsa.PersistKeyInCsp=$false
try {
    Write-AtomicText "$code/channel-key.xml" $rsa.ToXmlString($false)
    $envelope=@{payload=[Convert]::ToBase64String($bytes);signature=[Convert]::ToBase64String($rsa.SignData($bytes,'SHA256'))}
    $verified=Read-SignedCatalog ($envelope|ConvertTo-Json -Compress)
    if($verified.version -ne '1.0.1'){throw 'signed fixture'}
    $envelope.payload=[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes('{}'))
    $blocked=$false;try{$null=Read-SignedCatalog ($envelope|ConvertTo-Json -Compress)}catch{$blocked=$true};if(!$blocked){throw 'tampered catalog accepted'}
}finally{$rsa.Dispose()}
$dest=Join-Path $Workspace 'stage'
$null=Expand-VerifiedPackage $zip $dest $asset '1.0.1'
$bad=$asset.Clone();$bad.sha256='0'*64;$blocked=$false
try{$null=Expand-VerifiedPackage $zip ($dest+'-bad') $bad '1.0.1'}catch{$blocked=$true};if(!$blocked){throw 'tampered digest accepted'}
foreach($badPath in '../fixture','/absolute','a:b','foo/../bar','NUL','foo\bar','file.'){
    $blocked=$false;try{$null=Safe-Child $dest $badPath}catch{$blocked=$true};if(!$blocked){throw 'unsafe path accepted'}
}
$installRoot=Join-Path $Workspace 'installed'
Write-AtomicText "$installRoot/看直播.exe" 'old fixture'
Write-AtomicText "$installRoot/data/fixture.txt" 'private fixture'
Write-AtomicText "$installRoot/live-hub.json" '{}'
Install-InPlace $dest
if([IO.File]::ReadAllText("$installRoot/看直播.exe") -ne 'fixture replacement' -or [IO.File]::ReadAllText("$installRoot/data/fixture.txt") -ne 'private fixture' -or [IO.File]::ReadAllText("$installRoot/live-hub.json") -ne '{}'){throw 'replacement or private state incorrect'}
$prior=[IO.File]::ReadAllText("$installRoot/.jubo-updates/previous.txt")
if([IO.File]::ReadAllText("$installRoot/.jubo-updates/$prior/files/看直播.exe") -ne 'old fixture'){throw 'rollback missing'}
Write-Output 'PASS signed catalog, tampering, zip digest, path constraints, in-place update, data preservation and backup'


# Force a mid-transaction failure after changing a different managed file.
Write-AtomicText "$dest/assets/updater/Start-Update.ps1" '# next fixture'
Write-AtomicText "$dest/看直播.exe" 'second fixture'
$lock=[IO.File]::Open("$installRoot/看直播.exe",'Open','Read','Read')
try{
    $failed=$false;try{Install-InPlace $dest}catch{$failed=$true}
    if(!$failed){throw 'locked target unexpectedly updated'}
}finally{$lock.Dispose()}
if([IO.File]::ReadAllText("$installRoot/assets/updater/Start-Update.ps1") -ne '# synthetic input' -or
    [IO.File]::ReadAllText("$installRoot/看直播.exe") -ne 'fixture replacement'){throw 'partial installation not restored'}
$Product='rust'
$rustFixture=Join-Path $Workspace 'rust-package'
foreach($name in @('live-hub-rust.exe','portable.marker')){
    Write-AtomicText (Join-Path $rustFixture $name) ('fixture: '+$name)
}
$runtimeUpdater=Join-Path $rustFixture 'assets/updater'
[IO.Directory]::CreateDirectory($runtimeUpdater)|Out-Null
foreach($name in 'Start-Update.ps1','Core.ps1','Install.ps1','ManagedInstall.ps1','Recover-Update.ps1','channel-key.xml'){
    Copy-Item -LiteralPath (Join-Path $Source ('assets/updater/'+$name)) -Destination $runtimeUpdater
}
$rustFiles=@(foreach($file in Get-ChildItem -LiteralPath $rustFixture -File -Recurse){
    @{path=$file.FullName.Substring($rustFixture.Length+1).Replace('\','/');size=$file.Length;sha256=(Get-FileHash $file.FullName).Hash}
})
$rustManifest=Join-Path $rustFixture 'manifest.json'
Write-AtomicText $rustManifest (@{schema='livehub-rust-release/1';version='1.0.1';target='windows-x64';files=$rustFiles}|ConvertTo-Json -Depth 4)
Write-AtomicText ($rustManifest+'.sha256') ((Get-FileHash -LiteralPath $rustManifest).Hash.ToLowerInvariant()+'  manifest.json')
$rustZip=Join-Path $Workspace 'jubo-live-rust-1.0.1-win-x64-lite.zip'
New-FixtureZip $rustFixture $rustZip
$rustAsset=@{name=[IO.Path]::GetFileName($rustZip);size=(Get-Item $rustZip).Length;sha256=(Get-FileHash $rustZip).Hash}
$now=[DateTimeOffset]::UtcNow
$signer=[Security.Cryptography.RSACryptoServiceProvider]::new(2048,[Security.Cryptography.CspParameters]::new(24));$signer.PersistKeyInCsp=$false
$v2Signer=[Security.Cryptography.RSACryptoServiceProvider]::new(2048,[Security.Cryptography.CspParameters]::new(24));$v2Signer.PersistKeyInCsp=$false
try {
    Write-AtomicText "$code/channel-key.xml" $signer.ToXmlString($false)
    Write-AtomicText "$code/channel-next-key.xml" $v2Signer.ToXmlString($false)
    function Test-SignRustRecord($data,$key){
        $bytes=[Text.Encoding]::UTF8.GetBytes(($data|ConvertTo-Json -Depth 5 -Compress))
        return (@{payload=[Convert]::ToBase64String($bytes);signature=[Convert]::ToBase64String($key.SignData($bytes,'SHA256'))}|ConvertTo-Json -Compress)
    }
    $legacy=@{product='rust';version='1.0.1';schema=1;assets=@($rustAsset)}
    $legacyText=Test-SignRustRecord $legacy $signer
    $legacyRecord=Read-SignedCatalog $legacyText -ExpectedAnchor legacy
    if($legacyRecord.version -ne '1.0.1' -or (Test-CatalogFreshness $legacyRecord $now)){throw 'Legacy Rust channel compatibility failed'}
    $rustRecord=$legacy.Clone()
    $rustRecord.sequence=1
    $rustRecord.issuedAt=$now.AddMinutes(-1).ToString('o')
    $rustRecord.expiresAt=$now.AddMinutes(5).ToString('o')
    $rustRecord.keyId=Get-UpdateKeyId $v2Signer
    $freshText=Test-SignRustRecord $rustRecord $v2Signer
    $fresh=Read-SignedCatalog $freshText -ExpectedAnchor v2
    if(!(Test-CatalogFreshness $fresh $now) -or (Test-CatalogFreshness $fresh $now.AddMinutes(10))){throw 'Rust channel freshness failed'}
    $denied=$false
    try{$null=Read-SignedCatalog $legacyText -ExpectedAnchor v2}catch{$denied=$true}
    if(!$denied){throw 'Legacy signing key was accepted for the v2 URL'}
    $denied=$false
    try{$null=Read-SignedCatalog $freshText -ExpectedAnchor legacy}catch{$denied=$true}
    if(!$denied){throw 'Legacy URL accepted a v2 signature'}
    $denied=$false
    try{Assert-CatalogHistory $legacyRecord $fresh}catch{$denied=$true}
    if(!$denied){throw 'Rust channel trusted high-water mark not enforced'}
    $previous=$fresh.PSObject.Copy()
    $previous.sequence=$now.ToUnixTimeMilliseconds()+10
    $renewal=$legacy.Clone()
    Set-PublicationMetadata $renewal $previous $now 90 $rustRecord.keyId
    if($renewal.sequence -ne ($previous.sequence+1)){throw 'Publishing sequence was reset on a new workstation'}
    $bad=$false
    try{Set-PublicationMetadata $renewal $previous ($now.AddMinutes(-2)) 90 $rustRecord.keyId}catch{$bad=$true}
    if(!$bad){throw 'Signing accepted a clock older than the last issued record'}
    $changed=$renewal.Clone();$changedAsset=$rustAsset.Clone();$changedAsset.sha256='0'*64;$changed.assets=@($changedAsset)
    $bad=$false
    try{Set-PublicationMetadata $changed $previous $now 90 $rustRecord.keyId}catch{$bad=$true}
    if(!$bad){throw 'Signing allowed different package bytes for the same version'}
    $expired=$rustRecord.Clone()
    $expired.issuedAt=$now.AddDays(-2).ToString('o')
    $expired.expiresAt=$now.AddDays(-1).ToString('o')
    $oldOffline=$env:JUBO_UPDATE_OFFLINE_CATALOG
    $currentVersion='1.0.0'
    try {
        $env:JUBO_UPDATE_OFFLINE_CATALOG=Join-Path $Workspace 'expired-channel-v2.json'
        Write-AtomicText $env:JUBO_UPDATE_OFFLINE_CATALOG (Test-SignRustRecord $expired $v2Signer)
        $bad=$false
        try{Apply-Update}catch{$bad=$_.Exception.Message -match '离线更新通告已经过期'}
        if(!$bad){throw 'The installer did not reject the expired offline catalog before using its package'}
    }finally{$env:JUBO_UPDATE_OFFLINE_CATALOG=$oldOffline}
    function Test-RustChannelSources {
        $cache=Join-Path $Workspace 'catalog-cache'
        [IO.Directory]::CreateDirectory($cache)|Out-Null
        $catalogPath=Join-Path $cache 'channel.json'
        function Receive-PublicFile([string]$uri,[string]$path){
            $text=if($uri -eq 'legacy'){$legacyText}else{$freshText}
            Write-AtomicText $path $text
        }
        $result=Get-RustCatalog @('fresh') (Join-Path $cache 'test.catalog') 'legacy'
        if($result.sequence -ne 1){throw 'Rust updater did not choose the newest authentic catalog'}
        $result=Get-RustCatalog @() (Join-Path $cache 'test.catalog') 'legacy'
        if($result.sequence -ne 1){throw 'Rust updater did not preserve the authenticated catalog'}
    }
    Test-RustChannelSources
} finally {$v2Signer.Dispose();$signer.Dispose()}
$rustDest=Join-Path $Workspace 'rust-stage'
$null=Expand-VerifiedPackage $rustZip $rustDest $fresh.assets[0] '1.0.1'

$exeName='live-hub-rust.exe'
$installRoot=Join-Path $Workspace 'artifacts/release-1.0.0';[IO.Directory]::CreateDirectory($installRoot)|Out-Null
$installRoot=[IO.Path]::GetFullPath($installRoot)
Write-AtomicText (Join-Path $installRoot $exeName) 'old Rust build'
$ticket=[guid]::NewGuid().ToString('N');$junction=Join-Path (Split-Path $installRoot -Parent) 'current'
$parent=Split-Path $installRoot -Parent
New-Item -Path $junction -ItemType Junction -Target $installRoot|Out-Null
$journal=Install-ManagedRust $rustDest '1.0.1'
if((Get-Item $junction -Force).Target -ne (Join-Path $parent 'release-1.0.1') -or !(Test-Path $installRoot)){throw 'version switch or rollback lost'}
Repair-ManagedRust $parent
if((Get-Item $junction -Force).Target -ne $installRoot -or (Test-Path -LiteralPath $journal)){throw 'interrupted version switch did not roll back'}
$journal=Install-ManagedRust $rustDest '1.0.1'
$health=Join-Path $Workspace 'health.ok'
Write-AtomicText $health "$ticket`n1.0.1"
Wait-HealthyStart ([pscustomobject]@{HasExited=$false}) $health '1.0.1'
Confirm-ManagedRust $parent $journal (Split-Path $installRoot -Leaf)
if((Get-Item $junction -Force).Target -ne (Join-Path $parent 'release-1.0.1') -or (Test-Path -LiteralPath $journal)){throw 'confirmed Rust install did not persist'}
# In-place startup recovery runs from the installation directory as on a direct EXE launch.
$installRoot=Join-Path $Workspace 'interrupted-portable'
Write-AtomicText (Join-Path $installRoot $exeName) 'old portable application'
Write-AtomicText (Join-Path $installRoot 'data/fixture.json') 'user data'
$pendingTransaction=Install-InPlace $rustDest -DeferConfirmation
if(!(Test-Path -LiteralPath $pendingTransaction.pending)){throw 'portable transaction was not left pending'}
$stableRecovery=Safe-Child $pendingTransaction.backup 'engine/Recover-Update.ps1'
if(!(Test-Path -LiteralPath $stableRecovery -PathType Leaf)){throw 'durable recovery engine was not saved'}
# Simulate losing the new runtime helper after a partially completed rollback.
[IO.File]::Delete((Join-Path $installRoot 'assets/updater/Recover-Update.ps1'))
& $stableRecovery
if([IO.File]::ReadAllText((Join-Path $installRoot $exeName)) -cne 'old portable application' -or
   [IO.File]::ReadAllText((Join-Path $installRoot 'data/fixture.json')) -cne 'user data' -or
   (Test-Path -LiteralPath $pendingTransaction.pending)){throw 'direct portable startup did not restore the previous application'}
# Remove only the disposable test junction, never follow its target.
if((Get-Item $junction -Force).LinkType -ne 'Junction'){throw 'unexpected test link'}
[IO.Directory]::Delete($junction,$false)
Write-Output 'PASS in-place failure rollback, signed Rust package and catalog, interrupted managed rollback, and acknowledged version switch'
& (Join-Path $PSScriptRoot 'Test-Retention.ps1') -Workspace $Workspace
