param([Parameter(Mandatory)][string]$Version)
$Product='rust'

$ErrorActionPreference='Stop'
$env:PSModulePath=(Join-Path $PSHOME 'Modules')+';'+$env:PSModulePath
. (Join-Path $PSScriptRoot 'Core.ps1')
. (Join-Path $PSScriptRoot 'Install.ps1')

# Invoked by the healthy new process, including upgrades from pre-retention clients.
# The old updater passes its version and executable name through Start-Owner.
$previous=$env:JUBO_UPDATE_VERSION
$exeName=$env:JUBO_UPDATE_EXE
$installRoot=[IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..')).TrimEnd('\')
$pattern='^\d{1,8}\.\d{1,8}\.\d{1,8}$'
if($Version -notmatch $pattern -or $previous -notmatch $pattern -or
    [version]$previous -ge [version]$Version){return}

function Read-AppVersion([string]$path) {
    $meta=[Diagnostics.FileVersionInfo]::GetVersionInfo($path)
    if($meta.OriginalFilename -ne $originalName -or !$meta.FileVersion){throw 'Unknown program'}
    return ([version]$meta.FileVersion).ToString(3)
}
function Assert-Digest([string]$path,[string]$expected) {
    if($expected -notmatch '^[a-f0-9]{64}$' -or (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $expected){
        throw 'Modified or incomplete program file'
    }
}
function Remove-RecordedFiles([string]$root,$files) {
    # Never traverse or recursively delete a tree. Recheck each path immediately
    # before use. Additional files (including personal settings) stay in place.
    $dirs=@{}
    foreach($rel in $files){
        $path=Safe-Child $root $rel
        [IO.File]::Delete($path)
        for($dir=[IO.Path]::GetDirectoryName($path);$dir.Length -gt $root.Length;$dir=[IO.Path]::GetDirectoryName($dir)){
            $dirs[$dir]=$true
        }
    }
    foreach($dir in @($dirs.Keys|Sort-Object Length -Descending)+@($root)){
        if([IO.Directory]::Exists($dir) -and !([IO.File]::GetAttributes($dir) -band [IO.FileAttributes]::ReparsePoint) -and
           ![IO.Directory]::GetFileSystemEntries($dir).Length){[IO.Directory]::Delete($dir,$false)}
    }
}
function Read-Rollback([string]$dir,[switch]$Active) {
    $planPath=Safe-Child $dir 'plan.json'
    $plan=[IO.File]::ReadAllText($planPath)|ConvertFrom-Json
    $seen=@{}
    $oldVersion=$null
    $recorded=@()
    foreach($item in $plan){
        $rel=[string]$item.rel
        if($seen.ContainsKey($rel) -or (!(Is-Managed $rel) -and $rel -notin $exeName,($exeName+'.config') -and
            !($devLayout -and $rel -in 'live-title.lua','live-resync.lua'))){throw 'Unexpected backup path'}
        $seen[$rel]=$true
        if($Active){
            $target=Safe-Child $installRoot $rel
            if($item.next){Assert-Digest $target $item.next}
            elseif(Test-Path -LiteralPath $target){throw 'Installation changed'}
        }
        if(!$item.old){continue}
        $file=Safe-Child $dir ('files/'+$rel)
        Assert-Digest $file $item.old
        if($rel -eq $exeName){$oldVersion=Read-AppVersion $file}
        $recorded+='files/'+$rel
    }
    if(!$oldVersion){throw 'No previous launcher'}
    if($Product -eq 'cs' -and [IO.File]::ReadAllText((Safe-Child $dir 'committed')).Trim() -cne (Split-Path $dir -Leaf)){
        throw 'Uncommitted transaction'
    }
    if(!$devLayout){
        if('files/manifest.json' -notin $recorded){throw 'Missing rollback manifest'}
        $manifest=[IO.File]::ReadAllText((Safe-Child $dir 'files/manifest.json'))|ConvertFrom-Json
        if($Product -eq 'rust'){
            if($manifest.schema -cne 'livehub-rust-release/1' -or $manifest.version -ne $oldVersion){throw 'Wrong package'}
            $rows=$manifest.files
        }else{
            if($manifest.releaseVersion -ne $oldVersion){throw 'Wrong package'}
            $rows=$manifest.artifacts
        }
        $original=@{}
        foreach($row in $rows){$original[[string]$row.path]=[string]$row.sha256}
        if(!$original[$originalName]){throw 'Missing application identity'}
        foreach($item in $plan){
            if(!$item.old -or $item.rel -in 'manifest.json','manifest.json.sha256'){continue}
            $name=([string]$item.rel).Replace($exeName,$originalName)
            if($original[$name] -ne $item.old){
                # A locally customized file can be useful even after rollback expires.
                $recorded=@($recorded|Where-Object {$_ -ne ('files/'+$item.rel)})
            }
        }
    }
    [pscustomobject]@{Version=$oldVersion;Files=$recorded}
}
function Update-Rollbacks {
    $parent=Safe-Child $installRoot $(if($devLayout){'artifacts/updater'}else{'.jubo-updates'})
    if(Test-Path -LiteralPath (Safe-Child $parent 'pending.txt')){return}
    $keep=[IO.File]::ReadAllText((Safe-Child $parent 'previous.txt')).Trim()
    if($keep -cnotmatch '^[a-f0-9]{32}$' -or ($Product -eq 'cs' -and $keep -cne $Transaction)){return}
    $saved=Read-Rollback (Safe-Child $parent $keep) -Active
    if($saved.Version -ne $previous){throw 'Previous version not confirmed'}
    foreach($folder in Get-ChildItem -LiteralPath $parent -Directory -Force){
        if($folder.Name -eq $keep -or $folder.Name -cnotmatch '^[a-f0-9]{32}$' -or
            ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint)){continue}
        try {
            $dir=Safe-Child $parent $folder.Name
            if(![IO.File]::Exists((Safe-Child $dir 'plan.json'))){continue}
            $expired=Read-Rollback $dir
            if([version]$expired.Version -ge [version]$previous){continue}
            $files=@($expired.Files)
            foreach($rel in 'engine/Core.ps1','engine/Install.ps1','engine/ManagedInstall.ps1','engine/Recover-Update.ps1',
                    'health.ok','health.request','committed','plan.json'){
                if([IO.File]::Exists((Safe-Child $dir $rel))){$files+=$rel}
            }
            Remove-RecordedFiles $dir $files
        }catch{$script:skipped++}
    }
}

function Read-ReleaseFiles([string]$dir,[string]$number) {
    $path=Safe-Child $dir 'manifest.json'
    $digest=[IO.File]::ReadAllText((Safe-Child $dir 'manifest.json.sha256')).Trim()
    if($digest -notmatch '^([a-f0-9]{64})  manifest\.json$'){throw 'Missing manifest checksum'}
    Assert-Digest $path $Matches[1]
    $manifest=[IO.File]::ReadAllText($path)|ConvertFrom-Json
    if($manifest.schema -cne 'livehub-rust-release/1' -or $manifest.version -cne $number -or
       $manifest.target -cne 'windows-x64' -or $manifest.stage -cne 'release'){throw 'Not a managed release'}
    $seen=@{'manifest.json'=$true;'manifest.json.sha256'=$true}
    foreach($row in $manifest.files){
        $rel=[string]$row.path
        if($seen.ContainsKey($rel) -or !(Is-Managed $rel)){throw 'Unexpected file'}
        Assert-Digest (Safe-Child $dir $rel) $row.sha256
        $seen[$rel]=$true
    }
    if(!$seen['portable.marker'] -or !$seen['assets/updater/Start-Update.ps1'] -or !$seen[$exeName] -or
       (Read-AppVersion (Safe-Child $dir $exeName)) -ne $number){throw 'Wrong application'}
    return $seen.Keys
}
function Update-ManagedReleases {
    $parent=Split-Path $installRoot -Parent
    if((Split-Path $installRoot -Leaf) -cne "release-$Version" -or
       (Test-Path -LiteralPath (Safe-Child $parent 'update-managed.pending.json'))){return}
    $keep=[IO.File]::ReadAllText((Safe-Child $parent 'update-managed.previous.txt')).Trim()
    if($keep -cne "release-$previous"){return}
    $null=Read-ReleaseFiles $installRoot $Version
    $null=Read-ReleaseFiles (Get-ManagedVersion $parent $keep) $previous
    $folders=@(Get-ChildItem -LiteralPath $parent -Directory -Force)
    $links=@($folders|Where-Object {$_.Attributes -band [IO.FileAttributes]::ReparsePoint})
    foreach($folder in $folders){
        if(($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
           $folder.Name -cnotmatch '^release-(\d+\.\d+\.\d+)$'){continue}
        $number=$Matches[1]
        try {
            if([version]$number -ge [version]$previous){continue}
            $dir=Get-ManagedVersion $parent $folder.Name
            if($links|Where-Object {$_.Target -contains $dir}){continue}
            if(![IO.File]::Exists((Safe-Child $dir 'manifest.json'))){continue}
            $files=@(Read-ReleaseFiles $dir $number)
            if((Get-ManagedInstallRoot $installRoot) -ne $installRoot){return}
            # A running launcher is protected even when it is older than the rollback.
            $oldExe=Safe-Child $dir $exeName
            $handle=[IO.File]::Open($oldExe,'Open','Read','None')
            $handle.Dispose()
            Remove-RecordedFiles $dir (@($exeName)+@($files|Where-Object {$_ -ne $exeName}))
        }catch{$script:skipped++}
    }
}

$originalName='live-hub-rust.exe'
if($exeName -ne $originalName){return}
$devLayout=$false
$managed=Get-ManagedInstallRoot $installRoot
if($managed){$installRoot=$managed}
$lockName='Local\JuboLive.Install.rust'

$skipped=0
$mutex=[Threading.Mutex]::new($false,$lockName)
$held=$false
try {
    try{$held=$mutex.WaitOne(60000)}catch [Threading.AbandonedMutexException]{return}
    if(!$held){return}
    if((Read-AppVersion (Safe-Child $installRoot $exeName)) -ne $Version){return}
    if($managed){Update-ManagedReleases}else{Update-Rollbacks}
    if($skipped){Write-Warning "Skipped $skipped unverified or busy backups.";exit 2}
}finally{
    if($held){$mutex.ReleaseMutex()}
    $mutex.Dispose()
}
