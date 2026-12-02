# Shared by the C# and Rust Windows launchers. Windows PowerShell 5.1+.
$ErrorActionPreference='Stop'
$ProgressPreference='SilentlyContinue'
Add-Type -AssemblyName System.IO.Compression
[Net.ServicePointManager]::SecurityProtocol=[Net.SecurityProtocolType]::Tls12
function Write-AtomicText([string]$path,[string]$value,[switch]$Durable) {
    [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path))|Out-Null
    $temp=$path+'.'+[guid]::NewGuid().ToString('N')+'.tmp'
    try {
        if($Durable){
            $file=[IO.File]::Open($temp,'CreateNew','Write','None')
            try{$bytes=[Text.Encoding]::UTF8.GetBytes($value);$file.Write($bytes,0,$bytes.Length);$file.Flush($true)}finally{$file.Dispose()}
        }else{[IO.File]::WriteAllText($temp,$value,[Text.UTF8Encoding]::new($false))}
        if([IO.File]::Exists($path)){[IO.File]::Replace($temp,$path,[System.Management.Automation.Language.NullString]::Value)}
        else {try{[IO.File]::Move($temp,$path)}catch [IO.IOException]{if(![IO.File]::Exists($path)){throw};[IO.File]::Replace($temp,$path,[System.Management.Automation.Language.NullString]::Value)}}
    } finally {if([IO.File]::Exists($temp)){[IO.File]::Delete($temp)}}
}
function Get-UpdateKeyId($rsa) {
    $key=$rsa.ExportParameters($false)
    $sha=[Security.Cryptography.SHA256]::Create()
    try { return [BitConverter]::ToString($sha.ComputeHash([byte[]]($key.Modulus+$key.Exponent))).Replace('-','').ToLowerInvariant() }
    finally { $sha.Dispose() }
}

function Read-SignedCatalog([string]$text,[ValidateSet('any','legacy','v2')][string]$ExpectedAnchor='any') {
    if($text.Length -gt 65536){throw '签名清单过大'}
    $box=$text|ConvertFrom-Json
    $bytes=[Convert]::FromBase64String($box.payload);$sig=[Convert]::FromBase64String($box.signature)
    $rsa=[Security.Cryptography.RSACryptoServiceProvider]::new([Security.Cryptography.CspParameters]::new(24));$rsa.PersistKeyInCsp=$false
    $keyId=$null;$v2Key=$false
    try {
        $keys=@()
        if($ExpectedAnchor -ne 'v2'){$keys+='channel-key.xml'}
        if($Product -eq 'rust' -and $ExpectedAnchor -ne 'legacy'){$keys+='channel-next-key.xml'}
        foreach($name in $keys){
            $path=Join-Path $PSScriptRoot $name
            if(![IO.File]::Exists($path)){continue}
            $rsa.FromXmlString([IO.File]::ReadAllText($path))
            if($rsa.VerifyData($bytes,'SHA256',$sig)){
                $keyId=Get-UpdateKeyId $rsa
                $v2Key=$name -eq 'channel-next-key.xml'
                break
            }
        }
        if(!$keyId){throw '更新清单的发布者签名无效'}
    } finally {$rsa.Dispose()}
    $record=[Text.Encoding]::UTF8.GetString($bytes)|ConvertFrom-Json
    if($record.schema -ne 1 -or $record.product -cne $Product -or $record.version -notmatch '^\d{1,8}\.\d{1,8}\.\d{1,8}$'){throw '清单不属于此程序或不是正式版本'}
    $ver=[version]$record.version
    $expected=if($Product -eq 'cs'){@("jubo-live-$ver-win-x64-full.zip","jubo-live-$ver-win-x64-lite.zip")}else{@("jubo-live-rust-$ver-win-x64-lite.zip")}
    if(@($record.assets).Count -ne @($expected).Count){throw '更新清单附件不完整'}
    foreach($n in $expected){
        $a=@($record.assets|Where-Object name -ceq $n)
        if($a.Count -ne 1 -or $a[0].sha256 -notmatch '^[0-9a-f]{64}$' -or [long]$a[0].size -le 0 -or [long]$a[0].size -gt 512MB){throw '更新附件信息无效'}
    }
    $freshFields=@('sequence','issuedAt','expiresAt','keyId')
    if($v2Key -or @($record.PSObject.Properties.Name|Where-Object {$_ -in $freshFields}).Count){
        if($record.keyId -cne $keyId -or [string]$record.sequence -notmatch '^[1-9]\d{0,17}$' -or
            !$record.issuedAt -or !$record.expiresAt){throw '更新清单的新鲜度信息无效'}
        $issued=[DateTimeOffset]$record.issuedAt;$expires=[DateTimeOffset]$record.expiresAt
        if($expires -le $issued -or ($expires-$issued).TotalDays -gt 180){throw '更新清单的有效期无效'}
    }
    return $record
}

function Test-CatalogFreshness($record,[DateTimeOffset]$now) {
    return $record.sequence -and ([DateTimeOffset]$record.issuedAt) -le $now.AddMinutes(5) -and ([DateTimeOffset]$record.expiresAt) -gt $now
}

function Compare-Catalog($left,$right) {
    if([long]$left.sequence -ne [long]$right.sequence){return ([long]$left.sequence).CompareTo([long]$right.sequence)}
    return ([version]$left.version).CompareTo([version]$right.version)
}

function Assert-CatalogHistory($candidate,$previous) {
    if(!$previous){return}
    $olderVersion=[version]$candidate.version -lt [version]$previous.version
    if($olderVersion -or (Compare-Catalog $candidate $previous) -lt 0){throw '已验证过更新的正式清单，当前清单已过时'}
    if([long]$candidate.sequence -ne 0 -and [long]$candidate.sequence -eq [long]$previous.sequence){
        if($candidate.version -cne $previous.version -or $candidate.assets[0].sha256 -cne $previous.assets[0].sha256 -or
            $candidate.assets[0].size -ne $previous.assets[0].size -or ([DateTimeOffset]$candidate.issuedAt) -ne ([DateTimeOffset]$previous.issuedAt) -or
            ([DateTimeOffset]$candidate.expiresAt) -ne ([DateTimeOffset]$previous.expiresAt) -or
            $candidate.keyId -cne $previous.keyId){throw '更新来源发布了冲突的签名通告'}
    }
}
function Set-PublicationMetadata($record,$previous,[DateTimeOffset]$clock,[int]$validityDays,[string]$keyId) {
    $stamp=$clock.ToUnixTimeMilliseconds()
    if($previous){
        if($clock -lt ([DateTimeOffset]$previous.issuedAt)){throw 'The signing clock precedes the last signed publication.'}
        if([version]$record.version -lt [version]$previous.version){throw 'Do not sign an older release version.'}
        if($record.version -ceq $previous.version -and
           ($record.assets[0].name -cne $previous.assets[0].name -or
            $record.assets[0].sha256 -cne $previous.assets[0].sha256 -or
            $record.assets[0].size -ne $previous.assets[0].size)){
            throw 'Renewing a release must preserve the previously signed package bytes.'
        }
        $stamp=[Math]::Max($stamp,([long]$previous.sequence+1))
    }
    if($stamp -lt 1 -or $stamp -gt 999999999999999999L){throw 'The publication sequence is outside the supported range.'}
    $record.sequence=$stamp
    $record.issuedAt=$clock.ToString('o')
    $record.expiresAt=$clock.AddDays($validityDays).ToString('o')
    $record.keyId=$keyId
}

function Write-DownloadProgress([string]$path,[long]$downloaded,[long]$total) {
    try {
        $snapshot = [ordered]@{downloaded=$downloaded; total=$total} | ConvertTo-Json -Compress
        Write-AtomicText $path $snapshot
    } catch [IO.IOException] {
        # A reader may briefly hold the previous snapshot on Windows.
        Write-Verbose 'Download progress snapshot unavailable'
    }
}
function Receive-PublicFile([uri]$uri,[string]$path,[long]$limit,[int]$seconds,[string]$progressPath) {
    $hosts=@('github.com','api.github.com','raw.githubusercontent.com','release-assets.githubusercontent.com','objects.githubusercontent.com','cdn.jsdelivr.net','gcore.jsdelivr.net','fastly.jsdelivr.net','gh-proxy.com','gh-proxy.org','ghfast.top')
    $watch=[Diagnostics.Stopwatch]::StartNew()
    for($i=0;$i -lt 7;$i++){
        if($uri.Scheme -ne 'https' -or $uri.Port -ne 443 -or $uri.UserInfo -or $uri.Host -notin $hosts){throw '更新来源跳转至未允许的站点'}
        $req=[Net.HttpWebRequest]::Create($uri);$req.AllowAutoRedirect=$false;$req.UserAgent='JuboLive-Update/1';$req.UseDefaultCredentials=$false
        $left=$seconds-$watch.Elapsed.TotalSeconds
        if($left -le 0){throw '下载超时'}
        $req.Timeout=[int](1000*[Math]::Min(12,$left));$req.ReadWriteTimeout=[Math]::Max(1,$req.Timeout)
        $resp=$req.GetResponse()
        try {
            $code=[int]$resp.StatusCode
            if($code -in 301,302,303,307,308){$uri=[uri]::new($uri,$resp.Headers['Location']);continue}
            if($code -ne 200 -or $resp.ContentLength -gt $limit){throw '更新来源响应无效'}
            $inputStream=$resp.GetResponseStream()
            $file=[IO.File]::Open($path,'Create','Write','None')
            try {
                $buf=New-Object byte[] 65536
                $reportedAt=$watch.ElapsedMilliseconds
                while($true){
                    if($script:cancelFile -and [IO.File]::Exists($script:cancelFile)){throw '已取消更新'}
                    $remaining=$seconds-$watch.Elapsed.TotalSeconds
                    if($remaining -le 0){throw '下载超出时间限制'}
                    if($inputStream.CanTimeout){$inputStream.ReadTimeout=[Math]::Max(1,[int](1000*[Math]::Min(12,$remaining)))}
                    $n=$inputStream.Read($buf,0,$buf.Length)
                    if(!$n){break}
                    if($file.Length+$n -gt $limit){throw '下载超出大小限制'}
                    $file.Write($buf,0,$n)
                    if($progressPath -and ($watch.ElapsedMilliseconds-$reportedAt -ge 200 -or $file.Length -eq $limit)){
                        Write-DownloadProgress $progressPath $file.Length $limit
                        $reportedAt=$watch.ElapsedMilliseconds
                    }
                }
            } finally {$file.Dispose();$inputStream.Dispose()}
            return
        } finally {$resp.Dispose()}
    }
    throw '更新来源跳转过多'
}
function Get-Catalog {
    $name=if($Product -eq 'cs'){'jubo-live'}else{'jubo-live-rust'}
    $repo="xinshengxia/$name"
    $legacy="https://raw.githubusercontent.com/$repo/updates/channel.json"
    $file=if($Product -eq 'rust'){'channel-v2.json'}else{'channel.json'}
    $origin="https://raw.githubusercontent.com/$repo/updates/$file"
    $urls=@($origin,"https://gcore.jsdelivr.net/gh/$repo@updates/$file","https://cdn.jsdelivr.net/gh/$repo@updates/$file","https://gh-proxy.com/$origin")
    $tmp=Join-Path $cache ([guid]::NewGuid().ToString('N')+'.catalog')
    if($Product -eq 'rust'){
        try { return Get-RustCatalog $urls $tmp $legacy }
        finally { if([IO.File]::Exists($tmp)){[IO.File]::Delete($tmp)} }
    }
    try {
        foreach($url in $urls){
            try {
                Receive-PublicFile $url $tmp 65536 8
                $text=[IO.File]::ReadAllText($tmp);$record=Read-SignedCatalog $text
            }catch{continue}
            # An edge may still hold an older, valid catalog. Never replace a newer verified record.
            if([IO.File]::Exists($catalogPath)){
                try{$previous=Read-SignedCatalog ([IO.File]::ReadAllText($catalogPath))}catch{$previous=$null}
                if($previous -and [version]$previous.version -gt [version]$record.version){return $previous}
            }
            Write-AtomicText $catalogPath $text
            Write-AtomicText (Join-Path $cache 'latest.txt') $record.version
            return $record
        }
        throw '暂时无法取得有效的发布者签名清单。可稍后重试，或导入更新包与签名清单。'
    } finally {if([IO.File]::Exists($tmp)){[IO.File]::Delete($tmp)}}
}

function Get-RustCatalog([string[]]$urls,[string]$temporaryPath,[string]$legacyUrl) {
    $watch=[Diagnostics.Stopwatch]::StartNew()
    $now=[DateTimeOffset]::UtcNow
    $best=$null;$bestText=$null;$foundVersioned=$false
    $sources=@(foreach($url in $urls){@{url=$url;anchor='v2'}})
    if($legacyUrl){$sources+=@{url=$legacyUrl;anchor='legacy'}}
    foreach($source in $sources){
        $remaining=16-[int][Math]::Ceiling($watch.Elapsed.TotalSeconds)
        if($remaining -lt 1){break}
        try {
            Receive-PublicFile $source.url $temporaryPath 65536 ([Math]::Min(3,$remaining))
            $text=[IO.File]::ReadAllText($temporaryPath);$record=Read-SignedCatalog $text -ExpectedAnchor $source.anchor
        } catch { continue }
        if($source.anchor -eq 'legacy' -and [version]$record.version -ge [version]'1.1.9'){continue}
        if($record.sequence){
            $foundVersioned=$true
            if(!(Test-CatalogFreshness $record $now)){continue}
        }
        if($best -and [long]$best.sequence -ne 0 -and $best.sequence -eq $record.sequence){Assert-CatalogHistory $record $best}
        if(!$best -or ((Compare-Catalog $record $best) -gt 0 -and [version]$record.version -ge [version]$best.version)){
            $best=$record;$bestText=$text
        }
    }
    if(!$best -or ($foundVersioned -and !$best.sequence)){throw '未取得有效且未过期的更新通告，可稍后重试或选择离线更新。'}
    $mutex=[Threading.Mutex]::new($false,'Local\JuboLive.Catalog.rust');$held=$false
    try {
        try{$held=$mutex.WaitOne(4000)}catch [Threading.AbandonedMutexException]{$held=$true}
        if(!$held){throw '正在核对其他更新通告，请稍后重试'}
        $previous=$null
        if([IO.File]::Exists($catalogPath)){
            try{$previous=Read-SignedCatalog ([IO.File]::ReadAllText($catalogPath))}catch{}
        }
        if($previous -and (Compare-Catalog $best $previous) -lt 0){
            if(Test-CatalogFreshness $previous $now){return $previous}
            throw '当前更新通告已过时，暂时无法确认最新正式版本'
        }
        Assert-CatalogHistory $best $previous
        Write-AtomicText $catalogPath $bestText
        Write-AtomicText (Join-Path $cache 'latest.txt') $best.version
        return $best
    } finally { if($held){$mutex.ReleaseMutex()};$mutex.Dispose() }
}
function Get-Package($asset,[string]$ver,[string]$path) {
    $repo=if($Product -eq 'cs'){'jubo-live'}else{'jubo-live-rust'}
    $origin="https://github.com/xinshengxia/$repo/releases/download/v$ver/$($asset.name)"
    $progressPath=Join-Path $requestDir 'download.json'
    foreach($url in @($origin,"https://gh-proxy.com/$origin","https://ghfast.top/$origin")){
        try {
            Write-DownloadProgress $progressPath 0 $asset.size
            Set-ProgressText '正在下载更新包…'
            Receive-PublicFile $url $path ([long]$asset.size) 300 $progressPath
            Set-ProgressText '正在校验下载的更新包…'
            if((Get-Item -LiteralPath $path).Length -eq $asset.size -and (Get-FileHash -LiteralPath $path).Hash -eq $asset.sha256){return}
        }catch{if([IO.File]::Exists($script:cancelFile)){throw '已取消更新'}}
    }
    throw '直连和备用下载线路均未取得通过验证的安装包。可稍后重试或使用本地更新包。'
}
function Safe-Child([string]$root,[string]$relative) {
    if(!$relative -or $relative.Length -gt 400 -or $relative -match '[\\:\x00-\x1f*?"<>|]' -or $relative.StartsWith('/')){throw '安装包路径无效'}
    foreach($part in $relative.Split('/')){
        if(!$part -or $part -eq '.' -or $part -eq '..' -or $part -match '[. ]$|^(?i:CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(?:\.|$)'){throw '安装包路径不安全'}
    }
    $base=[IO.Path]::GetFullPath($root).TrimEnd('\')
    $full=[IO.Path]::GetFullPath((Join-Path $base ($relative.Replace('/','\'))))
    if(!$full.StartsWith($base+'\',[StringComparison]::OrdinalIgnoreCase)){throw '文件超出安装目录'}
    for($p=$full;$p.Length -ge $base.Length;$p=[IO.Path]::GetDirectoryName($p)){
        if(([IO.File]::Exists($p) -or [IO.Directory]::Exists($p)) -and ([IO.File]::GetAttributes($p) -band [IO.FileAttributes]::ReparsePoint)){throw '安装位置含链接，不能安全替换'}
        if($p -eq $base){break}
    }
    return $full
}
function Is-Managed([string]$rel) {
    if($rel -match '(?i)(^|/)(data|runtime|logs|profiles?|credentials|backups|[^/]*-(login|verify)-profile)(/|$)|(^|/)(live-hub|appsettings|favorites|history)\.json$|\.dpapi$|(^|/)\.env($|\.)|cookies?[^/]*\.txt(\.json)?$'){return $false}
    $top=$rel.Split('/')[0]
    if($Product -eq 'cs'){
        return ($top -in @('assets','licenses','fonts','lib','lua') -or $rel.StartsWith('bin/mpv/',[StringComparison]::OrdinalIgnoreCase) -or $rel -in @('看直播.exe','看直播.exe.config','使用说明.md','emoji-sheet.png','emoji-sheet.txt','deps.lock.json','THIRD_PARTY_NOTICES.md','Microsoft.Web.WebView2.Core.dll','Microsoft.Web.WebView2.WinForms.dll','AntdUI.dll','portable.marker','LICENSE','manifest.json'))
    }
    return ($top -in @('assets','licenses','docs') -or $rel -in @('live-hub-rust.exe','README.md','THIRD_PARTY_NOTICES.md','LICENSE','使用说明.md','SOURCE.txt','portable.marker','Cargo.lock','components.json','manifest.json','manifest.json.sha256'))
}
function Expand-VerifiedPackage([string]$zip,[string]$dest,$asset,[string]$version) {
    if(Test-Path -LiteralPath $dest){throw '验包目录必须为空的新位置'}
    $seen=@{};$total=0L
    $f=[IO.File]::Open($zip,'Open','Read','Read');$ar=$null
    try {
        $sha=[Security.Cryptography.SHA256]::Create()
        try{$digest=[BitConverter]::ToString($sha.ComputeHash($f)).Replace('-','')}finally{$sha.Dispose()}
        if($f.Length -ne [long]$asset.size -or $digest -ne $asset.sha256){throw '安装包与签名清单的 SHA-256 不匹配'}
        $f.Position=0
        $ar=[IO.Compression.ZipArchive]::new($f,[IO.Compression.ZipArchiveMode]::Read,$true)
        [IO.Directory]::CreateDirectory($dest)|Out-Null
        if($ar.Entries.Count -gt 10000){throw '安装包条目过多'}
        foreach($e in $ar.Entries){
            $rel=$e.FullName;if($rel.EndsWith('/')){continue}
            if($seen.ContainsKey($rel) -or !(Is-Managed $rel) -or (($e.ExternalAttributes -shr 16) -band 0xF000) -eq 0xA000){throw '安装包包含非程序文件或重名条目'}
            $total+=$e.Length
            if($e.Length -gt 512MB -or $total -gt 2GB){throw '解压大小超限'}
            $target=Safe-Child $dest $rel;[IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($target))|Out-Null
            $src=$e.Open();$dst=[IO.File]::Open($target,'CreateNew','Write','None')
            try {
                $buffer=New-Object byte[] 65536
                while(($count=$src.Read($buffer,0,$buffer.Length)) -gt 0){
                    if($dst.Length+$count -gt $e.Length){throw '解包大小超过清单'}
                    $dst.Write($buffer,0,$count)
                }
                if($dst.Length -ne $e.Length){throw '解包不完整'}
            } finally {$src.Dispose();$dst.Dispose()}
            $seen[$rel]=$true
        }
    } finally {if($ar){$ar.Dispose()};$f.Dispose()}
    $manifestFile=Join-Path $dest 'manifest.json'
    $manifest=[IO.File]::ReadAllText($manifestFile)|ConvertFrom-Json
    $listed=@{'manifest.json'=$true}
    if($Product -eq 'cs'){
        if($manifest.releaseVersion -ne $version -or $manifest.variant -ne $variant){throw '安装包版本或类型不符'}
        $rows=$manifest.artifacts
    }else{
        if($manifest.version -ne $version -or $manifest.target -ne 'windows-x64' -or $manifest.schema -cne 'livehub-rust-release/1'){throw 'Rust 安装包版本或平台不符'}
        $manifestHash=(Get-FileHash -LiteralPath $manifestFile).Hash.ToLowerInvariant()
        if([IO.File]::ReadAllText((Join-Path $dest 'manifest.json.sha256')).Trim() -cne ($manifestHash+'  manifest.json')){throw 'Rust 文件清单校验失败'}
        $rows=$manifest.files;$listed['manifest.json.sha256']=$true
    }
    foreach($row in $rows){
        $rel=[string]$row.path
        if($listed.ContainsKey($rel) -or !$seen.ContainsKey($rel)){throw '文件清单不完整'}
        $item=Safe-Child $dest $rel
        if((Get-Item -LiteralPath $item).Length -ne [long]$row.size -or (Get-FileHash -LiteralPath $item).Hash -ne $row.sha256){throw '程序文件校验失败'}
        $listed[$rel]=$true
    }
    $required=if($Product -eq 'cs'){'看直播.exe'}else{'live-hub-rust.exe'}
    if($listed.Count -ne $seen.Count -or !$listed.ContainsKey($required) -or !$seen.ContainsKey('assets/updater/Start-Update.ps1')){throw '缺少必需程序文件'}
    if($Product -eq 'rust'){
        $requiredRust=@('portable.marker','assets/updater/Core.ps1','assets/updater/Install.ps1','assets/updater/channel-key.xml')
        if([version]$version -ge [version]'1.1.9'){$requiredRust+=@('assets/updater/ManagedInstall.ps1','assets/updater/channel-next-key.xml')}
        foreach($name in $requiredRust){
            if(!$listed.ContainsKey($name)){throw '缺少 Rust 安装包必需文件'}
        }
    }
    return $manifest
}
