# 发布签名更新清单

从干净的正式提交构建 lite 包，核对 ZIP 和其 SHA-256 文件。发布机运行 scripts/Sign-UpdateChannel.ps1，传入 -Product rust、-Version、-PackageDirectory 、-Output 和 -PreviousCatalog。正常发布时把上一份已公开且验签通过的 channel-v2.json 作为 -PreviousCatalog。只有首次建立一个新渠道才使用 -FirstRelease。先以 -CheckKey 核对发布者密钥与客户端信任锚一致。私钥由 Windows 当前用户的 DPAPI 保护，仅保存在发布者本机及独立恢复备份。

Rust 1.1.9 起读取 updates 分支根目录的 channel-v2.json，使用 assets/updater/channel-next-key.xml 验签。发布正常签名通告时使用默认签名模式，并将同一文件作为 channel-v2.json 加入 Release，以支持离线导入。

## Rust 发行包

Windows 上以 `scripts/Publish-Release.ps1 -Variant lite -OutputDirectory <空目录>` 从干净的提交生成正式 lite ZIP 和 SHA-256 文件。脚本使用 `rust-toolchain.toml` 中的 Rust 版本，需要能调用 Windows GNU 的 `windres` 与 `gcc`。包内 `manifest.json` 覆盖最终文件及许可，公开前在隔离环境核对实际 ZIP、源代码附件、提交范围和 CI 输出。`publish-summary.json` 用于本机记录。如有 Windows 代码签名证书，可用发布脚本的证书选项及 `-RequireSignature`。

Rust 1.1.8 等订阅旧渠道的版本只读取 channel.json，也只信任旧公钥。原发布者私钥可用时，在相同包上用 -Legacy -CheckKey 核对旧密钥，再以 -Legacy 签发独立的 channel.json。两份通告包含完全相同的版本、文件名、字节数和 SHA-256。旧密钥缺失时，旧客户端无法验证新的通告，现有 channel.json 保持原样。

Rust v2 通告包含签发时间、过期时间、单调递增序号与公钥标识，默认有效 90 天。签发序号必须大于上一份已签通告，签发时钟须与其顺序一致。同一版本续签时保留附件的原字节、文件名和摘要。离线安装也检查有效期。公开附件重新下载并核验通过后，在同一仓库的 updates 分支根目录快进发布已验证的通告。分别用旧版和新版更新器验证实际发现的版本与 ZIP。新版继续检查通告时效和已验证版本，自动检查提示可用版本，用户在程序内点击更新后开始下载及替换。

## 安装恢复

Rust 更新器保留上一个程序版本。管理式安装在单次 NTFS 目录联接更新之前保存待确认记录，GUI 首次启动并报告正确版本后才确认。启动失败时回退旧版本。更新任务被系统中断后，直接启动程序或通过开始菜单进入时也会先处理待确认事务。管理式安装会恢复原目录联接，便携包会按日志恢复先前文件，然后启动可用版本。
