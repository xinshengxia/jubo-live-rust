param(
    [Parameter(Mandatory)][ValidateSet('cs','rust')][string]$Product,
    [string]$Version, [string]$PackageDirectory, [string]$Output,
    [string]$KeyFile,
    [switch]$Initialize,
    [switch]$CheckKey,
    [ValidateRange(1,180)][int]$ValidityDays = 90
)
$ErrorActionPreference='Stop'
if(!$KeyFile){
    $fileName=if($Product -eq 'rust'){'channel-key-v2.dpapi'}else{'channel-key.dpapi'}
    $KeyFile=Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) ('JuboLivePublisher/'+$fileName)
}
Add-Type -AssemblyName System.Security
$entropy=[Text.Encoding]::UTF8.GetBytes('JuboLive.UpdateChannel.SigningKey.v1')
$scope=[Security.Cryptography.DataProtectionScope]::CurrentUser
$rsa=[Security.Cryptography.RSACryptoServiceProvider]::new(3072,[Security.Cryptography.CspParameters]::new(24))
$rsa.PersistKeyInCsp=$false
try {
    if($Initialize -and $CheckKey){throw 'Choose either -Initialize or -CheckKey.'}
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
        [IO.File]::WriteAllText($Output,$rsa.ToXmlString($false),[Text.UTF8Encoding]::new($false))
        return
    }
    if($CheckKey -or $Product -eq 'rust'){
        $keyDirectory=Join-Path (Split-Path -Parent $PSScriptRoot) 'assets/updater'
        $publicKey=$rsa.ToXmlString($false)
        $matchingKey=$false
        $trustedKeys=@('channel-key.xml','channel-next-key.xml')
        if($Product -eq 'rust' -and !$CheckKey -and [version]$Version -ge [version]'1.1.9'){$trustedKeys=@('channel-next-key.xml')}
        foreach($name in $trustedKeys){
            $path=Join-Path $keyDirectory $name
            if([IO.File]::Exists($path) -and $publicKey -ceq ([IO.File]::ReadAllText($path)).Trim()){$matchingKey=$true;break}
        }
        if(!$matchingKey){throw 'The signing key does not match a published public key.'}
    }
    if($CheckKey){Write-Output 'The existing signing key matches a published public key.';return}
    if ($Version -notmatch '^\d+\.\d+\.\d+$') {throw 'Expected a stable release version'}
    $names=if($Product -eq 'cs'){@("jubo-live-$Version-win-x64-full.zip","jubo-live-$Version-win-x64-lite.zip")}else{@("jubo-live-rust-$Version-win-x64-lite.zip")}
    $assets=@(foreach($name in $names){
        $files=@(Get-ChildItem -LiteralPath $PackageDirectory -File -Recurse -Filter $name)
        if($files.Count -ne 1){throw "Expected exactly one $name"}
        $file=$files[0];$digest=(Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $side=[IO.File]::ReadAllText($file.FullName+'.sha256').Trim()
        if($side -cne ($digest+'  '+$name)){throw "Checksum mismatch: $name"}
        if($Product -eq 'rust'){
            $variant='lite'
            . (Join-Path (Split-Path -Parent $PSScriptRoot) 'assets/updater/Core.ps1')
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
    if($Product -eq 'rust'){
        $clock=[DateTimeOffset]::UtcNow
        $record.sequence=$clock.ToUnixTimeMilliseconds()
        $record.issuedAt=$clock.ToString('o')
        $record.expiresAt=$clock.AddDays($ValidityDays).ToString('o')
        $record.keyId=Get-UpdateKeyId $rsa
    }
    $json=$record|ConvertTo-Json -Compress -Depth 4
    $bytes=[Text.Encoding]::UTF8.GetBytes($json)
    $signature=$rsa.SignData($bytes,'SHA256')
    $record=[ordered]@{payload=[Convert]::ToBase64String($bytes);signature=[Convert]::ToBase64String($signature)}
    [IO.File]::WriteAllText($Output,($record|ConvertTo-Json -Compress),[Text.UTF8Encoding]::new($false))
} finally {$rsa.Dispose()}
