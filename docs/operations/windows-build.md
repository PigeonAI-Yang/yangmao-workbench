# Windows 构建及发行

公开仓的 [Windows CI and release build](../../.github/workflows/windows.yml) 在 GitHub 托管的 Windows 环境编译宿主、桌面壳和界面。主分支还组装公开发布目录，用隔离数据实测宿主和随包 Reader，并输出对应提交、版本和文件摘要。准备发行时，由获授权的发行操作员在主分支运行此工作流并选择 `package_setup`，下载同一次运行的未签名 Setup、SHA-256 和构建回执，再交给现有签发入口。工作流不上传 GitHub Release、不持有更新私钥，也不会更新客户端索引。

需要 Windows x64、Rust MSVC 与链接器、Node.js、NSIS、Python 3.11 及 uv。运行时输入须由可信环境从官方分发或锁定的依赖构造：CPython 3.11 x64（含标准库、SQLite 及许可）、uv、附依赖许可的 Reader 运行时，以及微软 Authenticode 有效的 WebView2 Evergreen 引导安装器（MicrosoftEdgeWebview2Setup.exe，约 2MB，构建链自官方 fwlink 下载并核验签名者必须为 Microsoft Corporation，字节身份入构建回执）。依赖以 reader/uv.lock 锁定，浏览器读取还需 Playwright；不嵌入真实浏览器 profile。

在仓库根运行以下命令。CONFIG 和公钥在源码的 packaging 目录，私钥不用于构建，也不交给外部 PR。

~~~powershell
$env:YANGMAO_UPDATE_PUBLIC_KEY_BASE64=(Get-Content packaging/update-public-key.txt -Raw).Trim()
cargo build --locked --release --target x86_64-pc-windows-msvc --bin yangmao-ops
cargo build --locked --release --target x86_64-pc-windows-msvc --manifest-path desktop/Cargo.toml --features workbench-next
npm ci
npm run build:next
~~~

暂存目录根放置 yangmao-ops-shell.exe；workbench/ 下放 yangmao-ops.exe、bundle.json、packaging/update.json（复制为 update.json）、dist-next（复制为 assets/）、本说明（位于 site/docs/operations/）、第三方许可、运行时与初始库。Reader 的 plugin.json、src/、scripts/reader_preflight.py 和 LICENSE 放在 workbench/plugins/yangmao.reader.pyaireader/0.1.0/。runtime/ 根为 python.exe 与 uv.exe；redist/ 根为 MicrosoftEdgeWebview2Setup.exe（Evergreen 引导安装器，安装时由它在线安装 WebView2 运行时；安装失败的报错文案必须带手动下载指路 https://go.microsoft.com/fwlink/p/?LinkId=2124703）。初始库用 checks/installed.py 的 seed() 生成，仅有空快照，不复制运营库。

~~~powershell
$stage = (Resolve-Path '<暂存目录>').Path
$inventory = Join-Path $stage 'payload-files.nsh'
$setup = Join-Path $stage 'YangmaoWorkbench-Setup-x64.exe'
python checks/bundle-verify.py --distribution $stage --nsis-files $inventory
if ($LASTEXITCODE -ne 0) { throw 'Bundle verification failed' }
makensis "/DINPUT_ROOT=$stage" "/DINVENTORY=$inventory" "/DOUTPUT_EXE=$setup" ((Resolve-Path packaging/workbench.nsi).Path)
if ($LASTEXITCODE -ne 0) { throw 'NSIS build failed' }
~~~

bundle.json 形状：{"schema_version":1,"version":"0.1.2","reader_version":"0.1.0","rollback_contract":"workbench-data.v1"}，实际版本以定版记录为准。Setup 不带 Authenticode；先完成包，再用独立 P-256 签发 latest.json，使用固定 GitHub 索引地址以及同仓库、对应版本的 Setup 资产 URL。使用 packaging/update-manifest.py sign --help 查看命令。把版本绑定到已核对的公开提交，建立草稿，上传安装包及签名清单，核对资产摘要，最后将该版发布为 Latest。随后匿名回读索引、清单及完整安装包，并从工作台实际检查。不要把变更指令或受信收件箱放进 GitHub Release。发行密钥只在受控发布机的仅发行身份可读目录；由受信发布角色保存加密离线备份并验证可恢复。轮换须先通过旧公钥可验证的发行把新公钥发给客户端；如果旧钥遗失且无备份，用可独立核对 SHA-256 的人工重新安装建立新信任链。不得悄悄替换公钥或使用新钥给旧客户端签发。

## 一次性迁移

仅适用于从早期试用安装迁移到此 GitHub 安装。先关闭试用版与 GitHub 版，并保留整份旧数据目录作为离线备份。新用户跳过此节。目录和版本都以安装后的实际信息为准，禁止用站点工作台的业务库作为来源。

先下载安装 GitHub Release 的同一 Setup，暂时不要打开新工作台。仅迁移 ops.sqlite3 的 SQLite 一致性备份和用户实际需要的插件数据；不复制任何程序目录、更新配置、updates/、版本/回退标记、锁、日志、浏览器会话或测试证书。Reader 的 provider 和路径保存在数据库；绝对路径必须从旧插件数据根重定位到新插件数据根，或在安装向导重新确认。由旧宿主管理的 reader.json 会重建。普通插件若有程序文件，用发行原件从插件中心重新登记；业务数据留在新数据目录。完成迁移后首开核对原记录、Reader 配置与 GitHub 更新状态；旧库仍保留以供核对。
