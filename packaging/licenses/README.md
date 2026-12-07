# 第三方组件

工作台自有代码使用 MIT。依赖许可证保持原样：

- Rust 和前端依赖的名称、版本和来源见 packages.json；对应许可文件位于本目录。缺少随 crate 打包的许可时，保留其上游项目许可。
- selectors 0.36.1 的 MPL 2.0 源码可从 <https://crates.io/crates/selectors/0.36.1> 获取。
- uv 0.10.8 的双许可见 uv/。CPython 许可在 runtime/Python-LICENSE.txt；Python wheels 的许可与元数据在 runtime/Lib/site-packages。Reader 自身许可与 Reader 源码相邻。
- NSIS 生成的安装程序使用的许可见 NSIS-COPYING.txt。
- 随 Setup 的 Microsoft WebView2 Evergreen Standalone Installer 是原始微软签名文件，适用其原许可及 [微软分发条款和说明](https://learn.microsoft.com/microsoft-edge/webview2/concepts/distribution)。
