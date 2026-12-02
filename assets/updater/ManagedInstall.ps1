function Set-ManagedJunction([string]$junction,[string]$target) {
    $item=Get-Item -LiteralPath $junction -Force
    if($item.LinkType -ne 'Junction'){throw '当前安装入口不是目录联接'}
    if(!('JuboLive.Junction' -as [type])){
        Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace JuboLive {
    public static class Junction {
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern SafeFileHandle CreateFile(string path, uint access, uint share, IntPtr security,
            uint disposition, uint flags, IntPtr templateFile);

        [DllImport("kernel32.dll", SetLastError = true)]
        static extern bool DeviceIoControl(SafeFileHandle device, uint code, byte[] input,
            int inputSize, IntPtr output, int outputSize, out uint bytesReturned, IntPtr overlapped);

        public static void Retarget(string junction, string target) {
            const uint mountPoint = 0xa0000003;
            const uint setReparsePoint = 0x000900a4;
            const uint writeAccess = 0x40000000;
            const uint shareAll = 7;
            const uint openExisting = 3;
            const uint openJunction = 0x02200000;
            byte[] nativeName = Encoding.Unicode.GetBytes(@"\??\" + target);
            byte[] displayName = Encoding.Unicode.GetBytes(target);
            int displayOffset = nativeName.Length + 2;
            int pathBufferSize = displayOffset + displayName.Length + 2;
            byte[] buffer = new byte[16 + pathBufferSize];
            Array.Copy(BitConverter.GetBytes(mountPoint), 0, buffer, 0, 4);
            Array.Copy(BitConverter.GetBytes(checked((ushort)(8 + pathBufferSize))), 0, buffer, 4, 2);
            Array.Copy(BitConverter.GetBytes(checked((ushort)nativeName.Length)), 0, buffer, 10, 2);
            Array.Copy(BitConverter.GetBytes(checked((ushort)displayOffset)), 0, buffer, 12, 2);
            Array.Copy(BitConverter.GetBytes(checked((ushort)displayName.Length)), 0, buffer, 14, 2);
            Array.Copy(nativeName, 0, buffer, 16, nativeName.Length);
            Array.Copy(displayName, 0, buffer, 16 + displayOffset, displayName.Length);
            using (SafeFileHandle file = CreateFile(junction, writeAccess, shareAll, IntPtr.Zero,
                   openExisting, openJunction, IntPtr.Zero)) {
                if (file.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error());
                uint ignored;
                if (!DeviceIoControl(file, setReparsePoint, buffer, buffer.Length, IntPtr.Zero, 0,
                                     out ignored, IntPtr.Zero))
                    throw new Win32Exception(Marshal.GetLastWin32Error());
            }
        }
    }
}
'@
    }
    [JuboLive.Junction]::Retarget($junction,$target)
    $actual=(Get-Item -LiteralPath $junction -Force).Target
    if([IO.Path]::GetFullPath([string]@($actual)[0]).TrimEnd('\') -ne $target){throw '更新入口回读失败'}
}

function Get-ManagedVersion([string]$parent,[string]$name) {
    if($name -notmatch '^release-\d+\.\d+\.\d+(?:-[a-z0-9.-]+)?$'){throw '安装版本目录名无效'}
    return Safe-Child $parent $name
}

function Get-ManagedInstallRoot([string]$root) {
    $parent=Split-Path $root -Parent
    if(!$parent -or (Split-Path $parent -Leaf) -ne 'artifacts'){return}
    $junction=Join-Path $parent 'current'
    $link=Get-Item -LiteralPath $junction -Force -ErrorAction SilentlyContinue
    if(!$link -or $link.LinkType -ne 'Junction'){return}
    $target=[IO.Path]::GetFullPath([string]@($link.Target)[0]).TrimEnd('\')
    if(($target -eq $root -or $junction -eq $root) -and
       (Split-Path $target -Parent) -eq $parent -and
       (Split-Path $target -Leaf) -match '^release-\d+\.\d+\.\d+(?:-[a-z0-9.-]+)?$'){
        return (Get-ManagedVersion $parent (Split-Path $target -Leaf))
    }
}

function Repair-ManagedRust([string]$parent) {
    $journal=Safe-Child $parent 'update-managed.pending.json'
    if(![IO.File]::Exists($journal)){return}
    $saved=[IO.File]::ReadAllText($journal)|ConvertFrom-Json
    $old=Get-ManagedVersion $parent $saved.old
    $next=Get-ManagedVersion $parent $saved.next
    if(![IO.File]::Exists((Join-Path $old 'live-hub-rust.exe'))){throw '未找到经登记的上一版启动器'}
    $link=Join-Path $parent 'current'
    $item=Get-Item -LiteralPath $link -Force
    if($item.LinkType -ne 'Junction'){throw '当前版本入口不再是目录联接'}
    $current=[IO.Path]::GetFullPath([string]@($item.Target)[0]).TrimEnd('\')
    if($current -eq $next){Set-ManagedJunction $link $old}
    elseif($current -ne $old){throw '安装入口已另行更改，保留待恢复记录'}
    [IO.File]::Delete($journal)
}

function Confirm-ManagedRust([string]$parent,[string]$journal,[string]$previous) {
    Write-AtomicText (Safe-Child $parent 'update-managed.previous.txt') $previous -Durable
    [IO.File]::Delete($journal)
}

function Assert-ManagedPayload([string]$payload,[string]$destination) {
    $sourceFiles=@(Get-ChildItem -LiteralPath $payload -File -Recurse -Force)
    if(@(Get-ChildItem -LiteralPath $destination -Recurse -Force -Attributes ReparsePoint).Count -or
        $sourceFiles.Count -ne @(Get-ChildItem -LiteralPath $destination -File -Recurse -Force).Count){throw '目标版本目录含额外文件或链接'}
    foreach($file in $sourceFiles){
        $relative=$file.FullName.Substring($payload.Length+1).Replace('\','/')
        $installed=Safe-Child $destination $relative
        if((Get-FileHash -LiteralPath $installed).Hash -ne (Get-FileHash -LiteralPath $file.FullName).Hash){throw '新版本目录回读失败'}
    }
}

function Install-ManagedRust([string]$payload,[string]$version) {
    $parent=Split-Path -Parent $installRoot
    $link=Join-Path $parent 'current'
    $journal=Safe-Child $parent 'update-managed.pending.json'
    Repair-ManagedRust $parent
    $current=Get-Item -LiteralPath $link -Force
    if($current.LinkType -ne 'Junction' -or [IO.Path]::GetFullPath([string]@($current.Target)[0]).TrimEnd('\') -ne $installRoot){throw '当前版本已变化，请重新检查'}
    $destination=Get-ManagedVersion $parent ("release-"+$version)
    if(![IO.Directory]::Exists($destination)){
        $stage=Safe-Child $parent ('update-stage-'+$ticket)
        if(Test-Path -LiteralPath $stage){throw '已有此次安装的暂存目录'}
        [IO.Directory]::CreateDirectory($stage)|Out-Null
        foreach($file in Get-ChildItem -LiteralPath $payload -File -Recurse -Force){
            $relative=$file.FullName.Substring($payload.Length+1).Replace('\','/')
            Replace-FromFile $file.FullName (Safe-Child $stage $relative)
        }
        Assert-ManagedPayload $payload $stage
        [IO.Directory]::Move($stage,$destination)
    } else { Assert-ManagedPayload $payload $destination }
    $plan=@{old=(Split-Path -Leaf $installRoot);next=(Split-Path -Leaf $destination)}
    Write-AtomicText $journal ($plan|ConvertTo-Json -Compress) -Durable
    Set-ManagedJunction $link $destination
    return $journal
}
