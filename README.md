<h1 align="center"><img src="./assets/128x128.png" width="48" height="48" align="absmiddle" alt=""> Nomo</h1>

<p align="center">
  <strong>Nomo 是新一代高性能 Markdown 编辑器，免费、开源。</strong>
</p>

<p align="center">
  我们用 Rust 重写了 Markdown 排版与渲染引擎，<br>
  为习惯 Typora 的写作者带来熟悉的所见即所得体验，也让长文更快呈现在眼前。
</p>

<p align="center">
  <a href="https://github.com/nomo-md/nomo/releases"><img src="https://img.shields.io/github/v/release/nomo-md/nomo?style=flat-square&amp;label=release&amp;color=ea7233" alt="已发布版本"></a>
  <a href="https://rust-lang.org/"><img src="https://img.shields.io/badge/Rust-24292f?style=flat-square&amp;logo=rust&amp;logoColor=white" alt="Rust"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-68707a?style=flat-square" alt="Windows、macOS 与 Linux">
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-2f7d6f?style=flat-square" alt="AGPL-3.0-or-later 许可证"></a>
  <a href="https://nomo-md.pages.dev/community/#qq"><img src="https://img.shields.io/badge/QQ%20%E7%BE%A4-144095237-1685d1?style=flat-square" alt="加入 QQ 群 144095237"></a>
  <a href="https://nomo-md.pages.dev/community/#discord"><img src="https://img.shields.io/badge/Discord-5865F2?style=flat-square" alt="加入 Discord"></a>
  <a href="https://atomgit.com/nomo-md/nomo"><img src="https://atomgit.com/nomo-md/nomo/star/badge.svg" alt="在 AtomGit 上为 Nomo 加星"></a>
</p>

<p align="center">
  <a href="https://nomo-md.pages.dev/download/"><strong>下载 Nomo</strong></a> ·
  <a href="https://nomo-md.pages.dev/guide/">使用手册</a> ·
  <a href="https://github.com/nomo-md/nomo/releases">更新记录</a> ·
  <a href="./README.en.md">English</a>
</p>

<p align="center">
  <img src="./assets/nomo-editor-zh.gif" width="900" alt="在 Nomo 双栏模式下勾选任务，查看 Markdown 源码同步变化，再切回正文撤销">
</p>

<p align="center">
  <a href="./examples/写作手记.md">演示文档</a> ·
  <a href="./sample.md">完整语法示例</a>
</p>

## 核心功能

- **编辑模式**　所见即所得、源码和双栏模式共享同一份文档和撤销记录。
- **Markdown 扩展**　支持表格、任务列表、代码高亮、LaTeX 公式、Mermaid 图表和脚注。输入 `/` 可快速插入内容。
- **本地文件**　直接打开文件或文件夹，无需注册。支持多标签、文档大纲和全局搜索，搜索范围包括未保存的修改。
- **排版与主题**　支持自定义字体、明暗主题、Knuth–Plass 断行、英文断词和悬挂标点。
- **打印与导出**　支持打印和导出 PDF、HTML、Word、PNG 长图。导出的 Word 文档保留可编辑的正文和表格。

<details>
<summary>WebDAV 同步（Beta）</summary>

在「设置 → 云端」中添加 WebDAV 文件夹。首次连接会下载所选目录下的全部文件，包括图片和附件。已下载的文档支持离线编辑。保存时先写入本机，联网后双向同步新增、修改和删除。若两端都修改了同一份文档，Nomo 会保留冲突副本。

</details>

## 性能测试

Nomo 优先排版可见区域，再按需加载后续内容。实测打开 10 MiB 的混合 Markdown 文档，首屏文字显示耗时 **203 ms**。

> 2026 年 11 月 7 日，Windows · Intel Core i5-12400，三轮中位数。计时从已运行的 Nomo 收到打开请求开始，到首屏文字出现为止。[查看六组测试与原始数据](./docs/performance.md)

## 下载与安装

| 系统 | 获取 Nomo |
| --- | --- |
| Windows x64 | [Microsoft Store](https://apps.microsoft.com/detail/9p1g24gk650z) · [安装包或免安装版](https://nomo-md.pages.dev/download/#windows-title) |
| macOS Apple Silicon | [DMG](https://nomo-md.pages.dev/download/#macos-title) · [Homebrew](https://nomo-md.pages.dev/download/#homebrew) |
| Linux x64 | [DEB 或 RPM](https://github.com/nomo-md/nomo/releases/latest) |

Windows 直接下载的安装程序和便携版目前均未签名。若系统阻止运行，建议使用 Microsoft Store 版。[代码签名政策](https://nomo-md.pages.dev/code-signing/) · [隐私政策](https://nomo-md.pages.dev/privacy/)

<details>
<summary>从源码运行 Nomo</summary>

Nomo 从 v0.7.0 起使用 Rust 和 GPUI 原生渲染。安装 stable Rust 和[对应平台的构建依赖](./docs/native-build.md)后，在仓库根目录按需运行以下命令。

```sh
cargo run --locked --bin nomo
cargo run --locked --bin nomo -- ./examples/写作手记.md
cargo check --locked --bin nomo
cargo build --locked --release --bin nomo
```

Windows 打包另需 NSIS 3。运行 `pwsh -File scripts/package-windows.ps1` 后，安装包和便携 ZIP 会输出到 `.artifacts/packages/`。启用 Windows 代码签名后，仅 [@LIXianSenQwQ](https://github.com/LIXianSenQwQ) 有权审批签名请求。

[代码地图](./CLASSMAP.md) · [开发记录](./docs/nomo-mark.md) · [测试工具](./test-lab/README.md)

</details>

## 社区与贡献

[QQ 群](https://nomo-md.pages.dev/community/#qq) · [Discord](https://nomo-md.pages.dev/community/#discord) · [linux.do](https://linux.do/)

遇到问题，欢迎[提交 Issue](https://github.com/nomo-md/nomo/issues)，附上系统、Nomo 版本和复现步骤。也欢迎从 `master` 创建分支并[提交 PR](https://github.com/nomo-md/nomo/pulls)。

Nomo 采用 [AGPL-3.0-or-later](./LICENSE) 许可，不单独提供商业授权。Lucide 图标采用 [ISC 许可](./src-gpui/assets/icons/LICENSE)，其他组件保留各自许可证。感谢 GPUI、pulldown-cmark、latex-rust、merman、resvg 等开源项目。
