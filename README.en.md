<p align="center">
  <img src="./assets/128x128.png" width="64" height="64" alt="Nomo icon">
</p>

<h1 align="center">Nomo</h1>

<p align="center">
  <strong>A free, open-source, high-performance WYSIWYG Markdown editor.</strong><br>
  Source and split-view editing, with math, diagrams, syntax highlighting, and fine typography.
</p>

<p align="center">
  <a href="https://github.com/nomo-md/nomo/releases"><img src="https://img.shields.io/github/v/release/nomo-md/nomo?style=flat-square&amp;label=release&amp;color=2f7d6f" alt="Published release"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-68707a?style=flat-square" alt="Windows, macOS, and Linux">
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-2f7d6f?style=flat-square" alt="AGPL-3.0-or-later license"></a>
  <a href="https://nomo-md.pages.dev/en/community/#discord"><img src="https://img.shields.io/badge/Discord-5865F2?style=flat-square&amp;logo=discord&amp;logoColor=white" alt="Join Discord"></a>
  <a href="https://nomo-md.pages.dev/en/community/#qq"><img src="https://img.shields.io/badge/QQ-144095237-1685d1?style=flat-square" alt="Join QQ group 144095237"></a>
</p>

<p align="center">
  <a href="https://github.com/nomo-md/nomo/releases"><strong>Download Nomo</strong></a> ·
  <a href="#features">Features</a> ·
  <a href="#performance-optimizations">Performance</a> ·
  <a href="./README.md">简体中文</a>
</p>

<p align="center">
  <img src="./assets/nomo-editor-en.gif" width="800" alt="Nomo Markdown editing demo in English">
</p>

## Features

- **Free and open source:** free to use under AGPL-3.0-or-later, with publicly available source code. Explore the code, report issues, or contribute improvements.
- **WYSIWYG editing:** see Markdown formatting as you edit. Switch to source or split view with the same document and undo history. Type `/` to insert content quickly.
- **Native performance:** built with Rust + GPUI. Load and lay out content on demand, prioritize the visible area, and reduce repeated parsing and unnecessary resource retention.
- **Rich Markdown support:** tables, syntax-highlighted code, LaTeX math, Mermaid diagrams, tasks, callouts, footnotes, inline comments, collapsible content, and front matter.
- **Fine typography and themes:** optional Knuth–Plass line breaking, English hyphenation, and hanging punctuation; four built-in themes, light and dark palettes, installed fonts, and theme import/export. Display-only hyphens never alter the source.
- **Cloud workspaces (Beta).** Configure a WebDAV connection and its root directory in Settings → Cloud. The workspace opens from its local folder, so downloaded notes can be edited offline. When connected, Nomo downloads the entire root, including attachments, in the background. Opening a pending note prioritizes its download. Saves write to disk immediately. Changes and deletions sync in both directions once connected, and simultaneous edits keep a conflict copy. The active workspace checks for cloud changes every minute and retries temporary locks. For servers without version tags, changes in modification time or size trigger a content check. Unchanged metadata is rechecked against file contents after 15 minutes or on manual sync. The cloud icon shows progress and provides manual sync. Changing the offline folder moves existing workspaces. Removing a connection keeps its local files.
- **A local document workspace:** a file tree, recent files, tabs, outlines, and in-document find and replace, with autosave, local snapshots, and workspace restoration. Documents stay in your own folders.
- **Global search:** press `Ctrl+Shift+F` (`⌘⇧F` on macOS) or open it from Find. The separate window shows the search scope and match count below the search field. Results are grouped by file. Click a match to jump to the text. Both Find and global search highlight the match and its line. Within the same document, a fully visible match stays in place. An off-screen match is centered when space permits. Search covers the workspace folder, or open tabs when working with individual documents, including unsaved edits.
- **Mini and document comparison:** keep the current document in a compact Markdown Mini window, with pinning on Windows. Windows comparison tabs can place two documents side by side.
- **Printing, exports and system integration:** choose **File → Print…** to print the current document, including unsaved edits. On Windows and macOS, preview pages, paper size, and orientation in the system print dialog. Linux uses the desktop print service, with preview availability depending on the desktop and installed previewer. Export HTML, PDF, and Word, retaining editable body text and tables in Word. Use macOS Quick Look, local image management, and optional PicGo uploads.

Nomo also includes Markdown linting, custom shortcuts, word counts, reading-time estimates, and five interface languages: Simplified Chinese, Traditional Chinese, English, Japanese, and Russian.

## Performance optimizations

From everyday notes to Markdown with images, code, and diagrams, Nomo uses native rendering and on-demand processing to reduce repeated work when opening, editing, and switching documents.

- **On-demand loading and layout:** prioritize visible content, prefetch adjacent regions as needed, and retire offscreen regions.
- **Shared document state:** WYSIWYG, source, and split views share a document session and history instead of keeping a separate full-text copy for each mode.
- **Bounded resources:** layout, images, highlighting, and enhanced rendering have budgets. Stale work is cancelled or invalidated, and related resources are reclaimed when documents close.

### Time to first visible content

| Test scenario | First visible content |
| --- | ---: |
| 5 MiB plain-text Markdown | **160 ms** |
| 10 MiB mixed Markdown with all node types | **203 ms** |
| Image-heavy document | **119 ms** |
| Seven Mermaid diagram types | **137 ms** |
| Code in 29 languages | **216 ms** |
| Multiple tabs: opening the fourth document | **146 ms** |

Tested on November 7, 2026, on Windows with an Intel Core i5-12400. Values are medians of three rounds, measured from an open request in an already running app until the first screen's text appears; app startup is excluded. See the [performance notes](./docs/performance.md) for the build, environment, and source data.

## Download and install

Starting with v0.7.0, official Nomo releases use the native Rust + GPUI architecture without WebView. Releases v0.6.x and earlier are the historical edition.

Get the version for your system from [GitHub Releases](https://github.com/nomo-md/nomo/releases):

| Platform | Release files |
| --- | --- |
| Windows x64 | `.exe` installer / portable `.zip` |
| macOS Apple Silicon | `.dmg` / `.app.tar.gz` |
| Linux x64 | `.deb` / `.rpm` |

The Windows installer and the portable `nomo.exe` available for direct download are currently unsigned. If Windows blocks them, try the [Microsoft Store edition](https://apps.microsoft.com/detail/9p1g24gk650z). See the [Code signing policy](https://nomo-md.pages.dev/en/code-signing/) for file verification and signing approvals.

You can edit local files without an account. The [Privacy policy](https://nomo-md.pages.dev/en/privacy/) explains drafts and offline copies, update checks, remote images, WebDAV sync and how to clear your data.

Open a local Markdown file or folder, or create a document from the home page. See [release notes](https://github.com/nomo-md/nomo/releases) for version changes and the [build guide](./docs/native-build.md) for platform builds and integrations.

## Run from source

Use stable Rust. The root workspace contains `src-gpui`, with dependencies locked in the root `Cargo.lock`. The current build uses `gpui-pre` / `gpui-pre-platform` **0.3.10**.

```sh
cargo run --locked --bin nomo
cargo run --locked --bin nomo -- /path/to/document.md
cargo check --locked --bin nomo
cargo build --locked --release --bin nomo
```

Windows requires MSVC C++ Build Tools, the Windows SDK, and PowerShell 7; packaging also needs NSIS 3. macOS requires full Xcode and the Metal toolchain. Linux prerequisites are listed in the [build guide](./docs/native-build.md).

One-command Windows packaging:

```powershell
pwsh -File scripts/package-windows.ps1
```

The installer and portable ZIP are written to `.artifacts/packages/`. See [NomoMark notes](./docs/nomo-mark.md) for the development entrypoint, [native test tools](./test-lab/README.md) for verification, and [CLASSMAP](./CLASSMAP.md) for code ownership.

## Contribute and license

Join the [Nomo community](https://nomo-md.pages.dev/en/community/) on Discord or QQ to ask questions and discuss features in development.

When reporting an [issue](https://github.com/nomo-md/nomo/issues), include your system, app version, reproduction steps, and a shareable sample. [Pull requests](https://github.com/nomo-md/nomo/pulls) are welcome.

Visit [linux.do](https://linux.do/) for community discussions.

Native development uses `master` as its mainline. Create feature branches from `master` and merge them back through pull requests; pushing code and publishing an official release are separate steps.

Project maintainers manage the codebase and review contributions. Once Windows code signing is enabled, only [@LIXianSenQwQ](https://github.com/LIXianSenQwQ) may approve or reject signing requests.

Nomo is licensed under [AGPL-3.0-or-later](./LICENSE) and offers no separate commercial license. Lucide icons retain their [ISC license](./src-gpui/assets/icons/LICENSE); other components retain their own licenses. Thanks to GPUI, pulldown-cmark, latex-rust, merman, resvg, and the projects behind them.
