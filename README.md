<p align="center">
  <img src="./assets/128x128.png" width="64" height="64" alt="Nomo 图标">
</p>

<h1 align="center">Nomo</h1>

<p align="center">
  <strong>免费、开源、高性能的所见即所得 Markdown 编辑器。</strong><br>
  支持源码与双栏编辑，集成公式、图表、代码高亮和精细排版。
</p>

<p align="center">
  <a href="https://github.com/nomo-md/nomo/releases"><img src="https://img.shields.io/github/v/release/nomo-md/nomo?style=flat-square&amp;label=release&amp;color=2f7d6f" alt="已发布版本"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-68707a?style=flat-square" alt="Windows、macOS 与 Linux">
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-2f7d6f?style=flat-square" alt="AGPL-3.0-or-later 许可证"></a>
  <a href="https://nomo-md.pages.dev/community/#qq"><img src="https://img.shields.io/badge/QQ%20%E7%BE%A4-144095237-1685d1?style=flat-square" alt="加入 QQ 群 144095237"></a>
  <a href="https://nomo-md.pages.dev/community/#discord"><img src="https://img.shields.io/badge/Discord-5865F2?style=flat-square&amp;logo=discord&amp;logoColor=white" alt="加入 Discord"></a>
</p>

<p align="center">
  <a href="https://github.com/nomo-md/nomo/releases"><strong>下载 Nomo</strong></a> ·
  <a href="#核心特性">核心特性</a> ·
  <a href="#性能优化">性能</a> ·
  <a href="./README.en.md">English</a>
</p>

<p align="center">
  <img src="./assets/nomo-editor-zh.gif" width="800" alt="Nomo 中文 Markdown 编辑演示">
</p>

## 核心特性

- **免费开源**：采用 AGPL-3.0-or-later 许可证，免费使用，源码公开。欢迎查看源码、反馈问题或参与改进。
- **所见即所得**：编辑时直接呈现 Markdown 格式，支持源码与双栏模式，切换时共用文档和撤销历史。输入 `/` 可快速插入内容。
- **原生高性能**：基于 Rust + GPUI，按需加载与排版，优先处理可见内容，减少重复解析和不必要的资源驻留。
- **丰富的 Markdown 支持**：表格、代码高亮、LaTeX 公式、Mermaid 图表、任务清单、Callout、脚注、行内注释、折叠内容与 Front Matter。
- **精细排版与主题**：可选 Knuth–Plass 断行、英文断词与悬挂标点；四套内置主题、明暗配色、本机字体选择和主题导入导出。显示用连字符不改写原文。
- **云端工作区（Beta）** · 在「设置 → 云端」配置 WebDAV、根目录和离线文件夹位置。工作区直接从本机打开，断网时也能编辑已下载的笔记。首次联网后会在后台下载整个根目录，包括图片和附件；点开尚未下载的笔记会优先下载。保存先写入本机，联网后双向同步新增、修改和删除。当前台持续打开云端工作区时，每分钟检查一次云端变化。遇到临时文件锁会自动重试。服务器不提供版本标记时，先检查修改时间和大小，即使两者都没有变化，也会在满 15 分钟后的下一次检查核对文件内容。点击「立即同步」可以提前核对。两边都修改时保留冲突副本。右下角云图标可查看进度、错误或立即同步。更改离线位置会迁移已有工作区；移除连接会保留本机文件。
- **本地文档工作区**：文件树、最近文件、多标签、大纲和文档内查找替换；支持自动保存、本地快照与工作区恢复。文档保存在自己的文件夹中。
- **全局搜索**：按 `Ctrl+Shift+F`（macOS 为 `⌘⇧F`），或从文档内查找进入独立搜索窗口。搜索框下方显示当前范围和匹配数量，结果按文件分组，单击即可定位原文。文档内查找和全局搜索都会标出命中词及其所在行。同一文档内，完整可见的命中原地高亮；屏外命中尽量居中显示。打开文件夹时搜索整个工作区，单独打开文档时搜索已打开的标签，包含未保存的编辑。
- **Mini 与文档对照**：Markdown Mini 将当前文档收进小窗，Windows 支持置顶；Windows 组合标签可将两份文档并排阅读。
- **打印、导出与系统集成**：在「文件 → 打印…」中选择打印机，打印当前文档（含未保存的修改）。Windows 和 macOS 的系统打印面板支持翻页预览，可在确认前检查纸张和方向。Linux 使用桌面打印服务，预览入口取决于桌面环境和已安装的预览器。支持导出 HTML、PDF 和 Word，Word 正文与表格可继续编辑；支持 macOS Quick Look、本地图片管理及可选的 PicGo 上传。

还提供 Markdown 格式检查、自定义快捷键、字数与阅读时间统计，以及简体中文、繁体中文、English、日本語、Русский 五种界面语言。

## 性能优化

从普通笔记到包含图片、代码和图表的 Markdown，Nomo 通过原生渲染与按需处理减少打开、编辑和切换时的重复工作。

- **按需加载与排版**：优先加载可见区域，按需预取相邻内容并回收离屏片段。
- **多视图共享文档**：所见即所得、源码和双栏共用文档会话与历史，避免每种模式各持有一份完整正文。
- **有界资源管理**：布局、图片、代码高亮和增强渲染采用预算控制；过期任务取消或失效，相关资源随文档关闭回收。

### 首屏可见时间

| 测试场景 | 首屏可见 |
| --- | ---: |
| 5 MiB 纯文本 Markdown | **160 ms** |
| 10 MiB 全节点混合 Markdown | **203 ms** |
| 图片瀑布流 | **119 ms** |
| 七类 Mermaid 图表 | **137 ms** |
| 29 种代码语言 | **216 ms** |
| 多标签：打开第 4 份文档 | **146 ms** |

2026-11-07，Windows / Intel Core i5-12400，三轮测试中位数；从已运行应用的打开请求到首屏文字出现，不含应用启动。测试构建、环境与原始数据见[性能说明](./docs/performance.md)。

## 下载与安装

从 v0.7.0 起，Nomo 正式版本采用 Rust + GPUI 原生架构，不再依赖 WebView。v0.6.x 及更早的 Releases 为历史版本。

从 [GitHub Releases](https://github.com/nomo-md/nomo/releases) 下载适合系统的版本：

| 系统 | 发行文件 |
| --- | --- |
| Windows x64 | `.exe` 安装版 / `.zip` 免安装版 |
| macOS Apple Silicon | `.dmg` / `.app.tar.gz` |
| Linux x64 | `.deb` / `.rpm` |

直接下载的 Windows 安装程序和便携版中的 `nomo.exe` 目前均未签名。若 Windows 阻止运行，建议使用 [Microsoft Store 版](https://apps.microsoft.com/detail/9p1g24gk650z)。文件核对方法和签名审批流程见[代码签名政策（Code signing policy）](https://nomo-md.pages.dev/code-signing/)。

本地编辑无需注册账号。有关草稿和离线副本、更新检查、远程图片、WebDAV 同步及数据清理，请参阅[隐私政策](https://nomo-md.pages.dev/privacy/)。

安装后打开本地 Markdown 文件或文件夹，也可以从文档主页新建。版本变化见[更新记录](https://github.com/nomo-md/nomo/releases)，各平台构建与集成说明见[构建指南](./docs/native-build.md)。

## 从源码运行

使用 stable Rust；根 workspace 的唯一成员是 `src-gpui`，依赖锁定在根 `Cargo.lock`。当前使用 `gpui-pre` / `gpui-pre-platform` **0.3.10**。

```sh
cargo run --locked --bin nomo
cargo run --locked --bin nomo -- /path/to/document.md
cargo check --locked --bin nomo
cargo build --locked --release --bin nomo
```

Windows 需要 MSVC C++ Build Tools、Windows SDK 和 PowerShell 7，打包另需 NSIS 3；macOS 需要完整 Xcode 与 Metal 工具链；Linux 依赖见[构建指南](./docs/native-build.md)。

Windows 一键打包：

```powershell
pwsh -File scripts/package-windows.ps1
```

安装包与便携 ZIP 输出到 `.artifacts/packages/`。NomoMark 开发入口、测试方法与代码归属分别见[开发记录](./docs/nomo-mark.md)、[原生测试工具](./test-lab/README.md)和 [CLASSMAP](./CLASSMAP.md)。

## 参与与许可

想问问 Nomo 怎么用，或聊聊正在做的功能？来 [Nomo 社区](https://nomo-md.pages.dev/community/) 加入 QQ 群或 Discord。

通过 [Issue](https://github.com/nomo-md/nomo/issues) 反馈问题时，请附系统、应用版本、复现步骤与可分享的样例；也欢迎提交 [Pull Request](https://github.com/nomo-md/nomo/pulls)。

社区交流见 [linux.do](https://linux.do/)。

原生开发以 `master` 为主线，新功能从 `master` 创建分支并通过 PR 合回；提交推送与正式版本发布分开进行。

项目维护者负责代码维护和审查。启用 Windows 代码签名后，仅 [@LIXianSenQwQ](https://github.com/LIXianSenQwQ) 有权审批签名请求。

Nomo 采用 [AGPL-3.0-or-later](./LICENSE) 许可，不提供单独的商业授权。Lucide 图标采用 [ISC 许可](./src-gpui/assets/icons/LICENSE)，其他组件保留各自许可证。感谢 GPUI、pulldown-cmark、latex-rust、merman、resvg 等开源项目。
