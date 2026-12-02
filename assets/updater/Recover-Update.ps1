# Recovery entry used before the GUI opens, including when launched directly as an EXE.
param([int]$WaitForOwner, [switch]$Relaunch)
$ErrorActionPreference='Stop'
$env:PSModulePath=(Join-Path $PSHOME 'Modules')+';'+$env:PSModulePath
$mutex=[Threading.Mutex]::new($false,'Local\JuboLive.Install.rust')
$held=$false
try {
    $Product='rust';$exeName='live-hub-rust.exe';$devLayout=$false
    . (Join-Path $PSScriptRoot 'Core.ps1')
    . (Join-Path $PSScriptRoot 'Install.ps1')
    $expectedJournalId=$null
    if((Split-Path $PSScriptRoot -Leaf) -eq 'engine'){
        $transaction=Split-Path $PSScriptRoot -Parent
        $backupParent=Split-Path $transaction -Parent
        $expectedJournalId=Split-Path $transaction -Leaf
        if($expectedJournalId -cnotmatch '^[0-9a-f]{32}$' -or (Split-Path $backupParent -Leaf) -ne '.jubo-updates'){
            throw '更新恢复程序位置无效'
        }
        $installRoot=Split-Path $backupParent -Parent
    }else{
        $installRoot=[IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..')).TrimEnd('\')
    }
    $managedRoot=Get-ManagedInstallRoot $installRoot
    $managedRust=[bool]$managedRoot
    if($managedRust){$installRoot=$managedRoot}

    # An in-place recovery needs to restore the previous executable. The
    # launching process hands off and exits before any files are replaced.
    if($WaitForOwner){
        $owner=Get-Process -Id $WaitForOwner -ErrorAction SilentlyContinue
        if($owner){
            try {
                if(!$owner.WaitForExit(5000)){throw '启动器尚未退出，无法恢复更新。'}
            } finally {$owner.Dispose()}
        }
    }
    try{$held=$mutex.WaitOne(0)}catch [Threading.AbandonedMutexException]{$held=$true}
    if(!$held){return} # The active installer still owns the transaction and restart.

    $managedParent=if($managedRust){Split-Path $installRoot -Parent}
    if($managedParent -and (Test-Path -LiteralPath (Safe-Child $managedParent 'update-managed.pending.json') -PathType Leaf)){
        Repair-ManagedRust $managedParent
    } else {
        $backupParent=Safe-Child $installRoot '.jubo-updates'
        $pending=Safe-Child $backupParent 'pending.txt'
        if(![IO.File]::Exists($pending)){return}
        if($expectedJournalId -and [IO.File]::ReadAllText($pending).Trim() -cne $expectedJournalId){
            throw '更新恢复记录在启动期间发生变化'
        }
        Repair-InPlace $backupParent
    }
    if($Relaunch){(Start-Owner '').Dispose()}
} catch {
    if($Relaunch){
        Add-Type -AssemblyName System.Windows.Forms
        [Windows.Forms.MessageBox]::Show(('无法恢复上次更新。'+[Environment]::NewLine+$_.Exception.Message),'看直播')|Out-Null
    }
    throw
} finally {
    if($held){$mutex.ReleaseMutex()}
    $mutex.Dispose()
}
