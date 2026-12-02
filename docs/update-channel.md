# 发布签名更新清单

从干净正式提交构建发布包，核对每个 ZIP 和其 SHA-256 文件。在发布机使用 Sign-UpdateChannel.ps1，传入 Product（cs 或 rust）、Version、PackageDirectory 和 Output。私钥由发布机当前 Windows 用户的 DPAPI 保护；发布目录只应包含公钥、签名清单与公开安装包。首次建立信任时用 Initialize 输出公钥；后续发布须使用与已安装客户端公钥配对的原签名密钥。私钥与独立恢复资料需由维护者安全保管。

用本地脚本验证签名与内容后，将 `channel.json` 添加到对应 GitHub Release 以支持离线导入。附件上传并验收后，在同一仓库的 `updates` 分支根目录发布对应通告。C# 使用原 `channel.json`，Rust 1.1.9 起使用 `channel-v2.json`。自动检查会显示可用正式版，用户点击更新后开始替换。

## Rust 发行包

Windows 上以 `scripts/Publish-Release.ps1 -Variant lite -OutputDirectory <空目录>` 从干净的提交生成正式 lite ZIP 和 SHA-256 文件。脚本使用 `rust-toolchain.toml` 中的 Rust 版本，需要能调用 Windows GNU 的 `windres` 与 `gcc`。包内 `manifest.json` 覆盖最终文件及许可，公开前还应在无个人数据的隔离环境核对实际 ZIP、源代码附件、提交范围和 CI 输出。`publish-summary.json` 用于本机记录，发布附件选择 ZIP、SHA-256 文件和 `channel.json`。如有 Windows 代码签名证书，可用发布脚本的证书选项及 `-RequireSignature`。更新清单的发布者签名由后续的 `Sign-UpdateChannel.ps1 -Product rust` 生成。

Rust 1.1.9 启用新的发布者签名密钥。`channel-v2.json` 以 `assets/updater/channel-next-key.xml` 验签。`updates/channel.json` 继续由旧客户端读取，保留其原签名版本。1.1.8 或更早版本需从正式 Release 下载 1.1.9 的 lite ZIP，校对 SHA-256，解压到新目录并迁移或显式指定数据目录，然后从新版继续检查更新。

Rust v2 通告包含签发时间、过期时间、单调递增序号与公钥标识，默认有效 90 天。发布或续期时审查 ZIP 和签名通告，将 Release 附件 `channel.json` 原样写入 `updates` 分支的 `channel-v2.json` 并快进发布。离线导入通过同一新公钥核验。存在已受信的更高版本时，客户端继续拒绝回退。

## 安装恢复

Rust 更新器保留上一个程序版本。管理式安装在单次 NTFS 目录联接更新之前保存待确认记录，GUI 首次启动并报告正确版本后才确认。启动失败时回退旧版本。更新任务被系统中断后，可通过项目启动脚本恢复待确认的管理式安装。便携包在程序目录内保留就地回退记录，下一次安装会先尝试处理之前未确认的事务。
