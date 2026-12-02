[CmdletBinding()]
param([string]$DataDirectory)
$ErrorActionPreference='Stop'
$project=Split-Path -Parent $PSScriptRoot
$binary=Join-Path $project 'artifacts\current\live-hub-rust.exe'
if(-not (Test-Path -LiteralPath $binary -PathType Leaf)){throw 'Build the application before launching (artifacts\current missing).'}
$artifacts=Join-Path $project 'artifacts'
if(Test-Path -LiteralPath (Join-Path $artifacts 'update-managed.pending.json') -PathType Leaf){
    $mutex=[Threading.Mutex]::new($false,'Local\JuboLive.Install.rust');$held=$false
    try {
        try{$held=$mutex.WaitOne(0)}catch [Threading.AbandonedMutexException]{$held=$true}
        if(!$held){return}
        $updater=Join-Path $artifacts 'current/assets/updater'
        . (Join-Path $updater 'Core.ps1')
        . (Join-Path $updater 'ManagedInstall.ps1')
        Repair-ManagedRust $artifacts
    } finally {if($held){$mutex.ReleaseMutex()};$mutex.Dispose()}
}
if(-not $DataDirectory){$DataDirectory=Join-Path $project '.local\user-data'}
$info=[Diagnostics.ProcessStartInfo]::new($binary)
$info.UseShellExecute=$false
$info.WorkingDirectory=$project
foreach($argument in @('--data-dir',[IO.Path]::GetFullPath($DataDirectory),'gui')){$info.ArgumentList.Add($argument)}
$process=[Diagnostics.Process]::Start($info)
if($null -eq $process){throw 'Application launcher did not start.'}
$process.Dispose()
