# 羊毛团工作台

Windows x64 本地运营工作台，带必装网页 Reader、插件中心和签名更新。程序通过开始菜单启动；宿主监听随机回环端口。首次启动使用空白模板，不连接任何原有任务、账号或发布系统。

从 [GitHub Releases](https://github.com/PigeonAI-Yang/yangmao-workbench/releases/latest) 下载 Windows 安装包，并对照该版公布的 SHA-256。Setup 不带 Authenticode；Windows 可能提示未知发布者。无需安装额外信任根或关闭系统防护。安装后在「设置 → 版本更新」检查。客户端固定发行公钥，验证更新清单的签名及下载包版本、平台、长度和 SHA-256，再提示确认重启。

<!-- ship-release:latest:start -->

工作台 0.1.2

修复
• 统一使用 GitHub 下载和签名更新渠道，提供独立 Windows 安装、必装 Reader 和开源构建入口。

<!-- ship-release:latest:end -->

从 [源码构建](docs/operations/windows-build.md)。开源代码采用 [MIT](LICENSE)；Reader 与其他随包依赖保留各自的许可。站点账号、个人浏览器配置、团队数据和发布服务不随包。

普通用户安装后不需要迁移步骤；已有非公开试用安装的用户参见[一次性迁移](docs/operations/windows-build.md#一次性迁移)。
