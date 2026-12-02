param(
    [Parameter(Mandatory)][ValidateSet('cs','rust')][string]$Product,
    [string]$Version, [string]$PackageDirectory, [string]$Output,
    [string]$KeyFile,
    [switch]$Initialize,
    [switch]$CheckKey,
    [switch]$Legacy,
    [string]$PreviousCatalog,
    [switch]$FirstRelease,
    [ValidateRange(1,180)][int]$ValidityDays = 90
)
$ErrorActionPreference='Stop'
$useLegacy=$Legacy -or $Product -eq 'cs'
if($Initialize -and ($CheckKey -or $useLegacy)){
    throw 'Only a new v2 channel key can be initialized. The legacy channel requires the original key.'
}
if(!$KeyFile){
    $fileName=if($useLegacy){'channel-key.dpapi'}else{'channel-key-v2.dpapi'}
    $KeyFile=Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) ('JuboLivePublisher/'+$fileName)
}
if(!$Initialize -and ![IO.File]::Exists($KeyFile)){
    throw 'The protected signing key is unavailable. Restore the original key for this channel.'
}
Add-Type -AssemblyName System.Security
$entropy=[Text.Encoding]::UTF8.GetBytes('JuboLive.UpdateChannel.SigningKey.v1')
$scope=[Security.Cryptography.DataProtectionScope]::CurrentUser
$rsa=[Security.Cryptography.RSACryptoServiceProvider]::new(3072,[Security.Cryptography.CspParameters]::new(24))
$rsa.PersistKeyInCsp=$false
try {
    if($Initialize -and (!$Output -or (Test-Path -LiteralPath $Output))){
        throw 'Choose a new public-key output path. Existing trust anchors are never overwritten.'
    }
    if ($Initialize -and !(Test-Path -LiteralPath $KeyFile)) {
        $dir=Split-Path -Parent $KeyFile
        [IO.Directory]::CreateDirectory($dir)|Out-Null
        $plain=[Text.Encoding]::UTF8.GetBytes($rsa.ToXmlString($true))
        try {$cipher=[Security.Cryptography.ProtectedData]::Protect($plain,$entropy,$scope)}
        finally {[Array]::Clear($plain,0,$plain.Length)}
        $f=[IO.File]::Open($KeyFile,'CreateNew','Write','None')
        try {$f.Write($cipher,0,$cipher.Length);$f.Flush($true)} finally {$f.Dispose()}
    }
    $plain=[Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes($KeyFile),$entropy,$scope)
    try {$rsa.FromXmlString([Text.Encoding]::UTF8.GetString($plain))} finally {[Array]::Clear($plain,0,$plain.Length)}
    if ($Initialize) {
        $public=[Text.Encoding]::UTF8.GetBytes($rsa.ToXmlString($false))
        $file=[IO.File]::Open($Output,'CreateNew','Write','None')
        try{$file.Write($public,0,$public.Length)}finally{$file.Dispose()}
        return
    }
    $keyName=if($useLegacy){'channel-key.xml'}else{'channel-next-key.xml'}
    $keyPath=Join-Path (Split-Path -Parent $PSScriptRoot) ('assets/updater/'+$keyName)
    if($rsa.ToXmlString($false) -cne ([IO.File]::ReadAllText($keyPath)).Trim()){
        throw 'The signing key does not match the client trust anchor for this channel.'
    }
    if($CheckKey){Write-Output 'The signing key matches the client trust anchor for this channel.';return}
    if ($Version -notmatch '^\d+\.\d+\.\d+$') {throw 'Expected a stable release version'}
    $previous=$null
    if($Product -eq 'rust'){
        . (Join-Path (Split-Path -Parent $PSScriptRoot) 'assets/updater/Core.ps1')
    }
    if(!$useLegacy){
        if(($PreviousCatalog -and $FirstRelease) -or (!$PreviousCatalog -and !$FirstRelease)){
            throw 'Provide the last published channel-v2.json with -PreviousCatalog, or explicitly use -FirstRelease when bootstrapping a new channel.'
        }
        if($PreviousCatalog){
            $previous=Read-SignedCatalog ([IO.File]::ReadAllText($PreviousCatalog)) -ExpectedAnchor v2
        }
    }
    $names=if($Product -eq 'cs'){@("jubo-live-$Version-win-x64-full.zip","jubo-live-$Version-win-x64-lite.zip")}else{@("jubo-live-rust-$Version-win-x64-lite.zip")}
    $assets=@(foreach($name in $names){
        $files=@(Get-ChildItem -LiteralPath $PackageDirectory -File -Recurse -Filter $name)
        if($files.Count -ne 1){throw "Expected exactly one $name"}
        $file=$files[0];$digest=(Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $side=[IO.File]::ReadAllText($file.FullName+'.sha256').Trim()
        if($side -cne ($digest+'  '+$name)){throw "Checksum mismatch: $name"}
        if($Product -eq 'rust'){
            $variant='lite'
            $stage=Join-Path ([IO.Path]::GetTempPath()) ('jubo-sign-'+[guid]::NewGuid().ToString('N'))
            try {
                $manifest=Expand-VerifiedPackage $file.FullName $stage @{size=$file.Length;sha256=$digest} $Version
                $source=& git -C (Split-Path -Parent $PSScriptRoot) rev-parse --verify HEAD
                if($LASTEXITCODE -ne 0 -or $manifest.stage -cne 'release' -or $manifest.sourceState -cne ('clean-git:'+$source) -or
                    !(Test-Path -LiteralPath (Join-Path $stage 'portable.marker') -PathType Leaf)){throw 'The ZIP is not a formal portable build of this Git checkout.'}
            } finally {
                if([IO.Directory]::Exists($stage)){[IO.Directory]::Delete($stage,$true)}
            }
        }
        [ordered]@{name=$name;sha256=$digest;size=$file.Length}
    })
    $record=[ordered]@{schema=1;product=$Product;version=$Version;assets=$assets}
    if(!$useLegacy){
        Set-PublicationMetadata $record $previous ([DateTimeOffset]::UtcNow) $ValidityDays (Get-UpdateKeyId $rsa)
    }
    $json=$record|ConvertTo-Json -Compress -Depth 4
    $bytes=[Text.Encoding]::UTF8.GetBytes($json)
    $signature=$rsa.SignData($bytes,'SHA256')
    $record=[ordered]@{payload=[Convert]::ToBase64String($bytes);signature=[Convert]::ToBase64String($signature)}
    [IO.File]::WriteAllText($Output,($record|ConvertTo-Json -Compress),[Text.UTF8Encoding]::new($false))
} finally {$rsa.Dispose()}
