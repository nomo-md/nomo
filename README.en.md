<h1 align="center"><img src="./assets/128x128.png" width="48" height="48" align="absmiddle" alt=""> Nomo</h1>

<p align="center">
  <strong>Nomo is a fast, free, open-source Markdown editor.</strong>
</p>

<p align="center">
  We rewrote our Markdown layout and rendering engine in Rust.<br>
  If you write in Typora, editing directly on the page will feel familiar.<br>
  Even with a long document, you can start reading while the rest takes shape.
</p>

<p align="center">
  <a href="https://github.com/nomo-md/nomo/releases"><img src="https://img.shields.io/github/v/release/nomo-md/nomo?style=flat-square&amp;label=release&amp;color=ea7233" alt="Published release"></a>
  <a href="https://rust-lang.org/"><img src="https://img.shields.io/badge/Rust-24292f?style=flat-square&amp;logo=rust&amp;logoColor=white" alt="Rust"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-68707a?style=flat-square" alt="Windows, macOS, and Linux">
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-2f7d6f?style=flat-square" alt="AGPL-3.0-or-later license"></a>
  <a href="https://nomo-md.pages.dev/en/community/#discord"><img src="https://img.shields.io/badge/Discord-5865F2?style=flat-square" alt="Join Discord"></a>
  <a href="https://nomo-md.pages.dev/en/community/#qq"><img src="https://img.shields.io/badge/QQ-144095237-1685d1?style=flat-square" alt="Join QQ group 144095237"></a>
  <a href="https://atomgit.com/nomo-md/nomo"><img src="https://atomgit.com/nomo-md/nomo/star/badge.svg" alt="Star Nomo on AtomGit"></a>
</p>

<p align="center">
  <a href="https://nomo-md.pages.dev/en/download/"><strong>Download Nomo</strong></a> ·
  <a href="https://nomo-md.pages.dev/en/guide/">Handbook</a> ·
  <a href="https://github.com/nomo-md/nomo/releases">Release notes</a> ·
  <a href="./README.md">简体中文</a>
</p>

<p align="center">
  <img src="./assets/nomo-editor-en.gif" width="900" alt="Check a task in split view, see the Markdown update, then undo the change in the formatted view">
</p>

<p align="center">
  <a href="./examples/writing-notes.md">Demo document</a> ·
  <a href="./sample.md">Markdown examples (Chinese)</a>
</p>

## Features

- **Editing modes** — WYSIWYG, source and split views share one document and one undo history.
- **Markdown extensions** — Tables, task lists, syntax highlighting, LaTeX equations, Mermaid diagrams and footnotes. Type `/` to open the insert menu.
- **Local files** — Open files or folders without an account. Use tabs, a document outline and full-text search across files, including unsaved changes.
- **Typography and themes** — Custom fonts, light and dark themes, Knuth–Plass line breaking, English hyphenation and hanging punctuation.
- **Print and export** — Print documents or export them as PDF, HTML, Word, or PNG images. Text and tables remain editable in Word.

<details>
<summary>WebDAV sync (Beta)</summary>

Add a WebDAV folder in Settings → Cloud. Nomo downloads the entire selected folder, including images and attachments. Downloaded files are available offline. Changes are saved locally first. When you reconnect, new files, edits and deletions sync in both directions. If both sides changed a file, Nomo keeps a conflict copy.

</details>

## Performance

Nomo lays out visible content first, then loads the rest on demand. In a test with a 10 MiB Markdown file containing mixed content, the first text appeared in **203 ms**.

> Median of three runs on Windows with an Intel Core i5-12400, November 7, 2026. Timing started when an already running instance received the open request and ended when text appeared on screen. [All six benchmarks and raw data](./docs/performance.md)

## Download and install

| Platform | Get Nomo |
| --- | --- |
| Windows x64 | [Microsoft Store](https://apps.microsoft.com/detail/9p1g24gk650z) · [Installer or portable ZIP](https://nomo-md.pages.dev/en/download/#windows-title) |
| macOS Apple Silicon | [DMG](https://nomo-md.pages.dev/en/download/#macos-title) · [Homebrew](https://nomo-md.pages.dev/en/download/#homebrew) |
| Linux x64 | [DEB or RPM](https://github.com/nomo-md/nomo/releases/latest) |

The Windows installer and portable executable are currently unsigned. If Windows blocks either download, try the Microsoft Store edition. [Code signing policy](https://nomo-md.pages.dev/en/code-signing/) · [Privacy policy](https://nomo-md.pages.dev/en/privacy/)

<details>
<summary>Run Nomo from source</summary>

Nomo has used Rust and GPUI for native rendering since v0.7.0. Install stable Rust and the [build dependencies for your platform](./docs/native-build.md), then choose a command to run from the repository root.

```sh
cargo run --locked --bin nomo
cargo run --locked --bin nomo -- ./examples/writing-notes.md
cargo check --locked --bin nomo
cargo build --locked --release --bin nomo
```

Packaging for Windows also requires NSIS 3. Run `pwsh -File scripts/package-windows.ps1` to create the installer and portable ZIP in `.artifacts/packages/`. Once Windows code signing is enabled, only [@LIXianSenQwQ](https://github.com/LIXianSenQwQ) may approve or reject signing requests.

[Code map](./CLASSMAP.md) · [Development notes](./docs/nomo-mark.md) · [Test tools](./test-lab/README.md)

</details>

## Community and contributing

[Discord](https://nomo-md.pages.dev/en/community/#discord) · [QQ](https://nomo-md.pages.dev/en/community/#qq) · [linux.do](https://linux.do/)

To [report a bug](https://github.com/nomo-md/nomo/issues), include your operating system, Nomo version and steps to reproduce it. We welcome [pull requests](https://github.com/nomo-md/nomo/pulls) from branches based on `master`.

Nomo is licensed under [AGPL-3.0-or-later](./LICENSE) with no separate commercial license. Lucide icons use the [ISC license](./src-gpui/assets/icons/LICENSE). Other components retain their own licenses. Thanks to GPUI, pulldown-cmark, latex-rust, merman, resvg and the projects behind them.
