# Nomo 原生代码职责索引

跨模块或职责不清时用本索引定位入口，以当前源码为准。旧 Web 索引已归档，不参与构建。

| 职责 | 主入口 | 边界 |
|---|---|---|
| 根构建、版本、锁文件 | `Cargo.toml`、`Cargo.lock` | 单成员 workspace；唯一产品版本；根 target；`vendor/gpui_platform_windows` 管理隐藏停帧、选段光标与跨屏、最大化恢复；`vendor/gpui_renderer_d3d11` 复用 GIF 纹理；`vendor/gpui_platform_macos` 修复 Touch Bar 关窗崩溃；`vendor/gpui_platform_linux` 管理 X11 输入法握手与窗口焦点；`vendor/merman-export` 按字体快照实际长度分配 |
| 启动、菜单、平台打开事件 | `src-gpui/src/main.rs`、`open_instance.rs`、`window_placement.rs` | 默认 Workspace 与 feature 开发入口；首个主窗口恢复上次的位置、大小与最大化状态；系统打开路由、Windows 同数据目录／会话的有界实例消息转交，无参数再次启动唤醒最近使用的工作区窗口，没有工作区窗口时才新建 |
| 文档主页、收藏与最近记录 | `src-gpui/src/ui/home.rs`、`home/browser.rs`、`home/views.rs`、`home/layout.rs`、`home/history.rs`、`home/menus.rs`、`home/catalog.rs`、`home/navigation.rs`、`home/folder_card.rs`、`home/document_card.rs`、`home/library.rs`、`home/library_order.rs`、`home/thumbnail.rs` | 无文件参数且关闭启动恢复或无可用布局时进入主页，可从“文件”菜单单独恢复草稿；主页、文件夹、已归档、收藏和搜索结果共用上次选择的列表或卡片视图，默认列表。最近文件夹按打开时间排列，复用文件夹动效，分隔条可拖动并记住行数；侧栏显示前五项收藏，单层分组和归档只写入本地记录，主页目录按打开方式设置选择窗口，已选目标不被工作区复用覆盖；卡片悬停时星标淡入、移出时淡出，指向星标时显示底色，点亮时星标回弹并向外散开彩点，减少动态效果时直接切换；文档与文件夹卡片可切换收藏，文件树目录右键支持收藏，主页收藏按项目类型显示图标；目录收藏定位到所属工作区的文件树，收藏路径独立于最近记录持久化且随应用内重命名更新；路径规范化去重，有界封面快照，灰白档案套仅前页使用正文缩略图、背页绘制线条；纸页同向错层与低前套独立弹簧，卡片和排序浮层共用封面 |
| 旧版记录兼容 | `src-gpui/src/legacy_records.rs`、`legacy_records/workspace_cleanup.rs`、`text_document/markdown_session/legacy.rs`、`ui/workspace/comparison_legacy.rs` | 按标签结构导入旧布局，清理坏记录前保留可恢复的草稿；读取失败静默重试，已导入的布局与已处理的草稿按标记去重 |
| 旧派生缓存回收 | `src-gpui/src/text_document/markdown_session/{recovery,cache_cleanup}.rs`、`ui/updates/installer.rs` | 后台扫描已退出且可独占租约的旧会话，只回收结构／统计索引；保留正文、历史和草稿，拒绝链接目录；更新缓存租约覆盖下载至安装准备，启动清理超过 24 小时且未占用的残留安装包 |
| 应用数据清理 | `src-gpui/src/app_data.rs`、`main.rs`、`ui/settings_window.rs`、`scripts/packaging/windows.nsi` | 设置分别恢复偏好／清除使用数据，卸载可全清；共享／独占锁、退出后按原范围清理和失败重试，不删除外部文档 |
| 默认应用外壳 | `src-gpui/src/ui/workspace.rs`、`workspace/toolbar.rs`、`workspace/search.rs`、`workspace/navigation.rs`、`workspace/focus_mode.rs`、`workspace_surface.rs` | 多标签、连体边框与阴影、精简模式与专注模式、三种文档导航布局和显隐生命周期、主页往返、模式、工具栏、搜索、自动保存；普通模式工作区左侧栏顶部显示主页入口，主页隐藏文档标签栏；侧栏宽度、左栏标签、分区比例与大纲显隐独立持久化 |
| 精简模式快速入口 | `src-gpui/src/ui/workspace/quick_open.rs`、`workspace/quick_open/`、`workspace/empty_sidebar.rs` | 精简模式的四格图标、菜单及原主页快捷键共用临时面板，复用主页收藏、分组、文件夹、归档和最近记录。仅搜索主页记录，支持悬停预览，标注当前文件夹和可恢复的多标签数量，打开文档时复用已有标签。未打开目录时，移入左栏可访问收藏和最近的文件夹 |
| 文件预览标签 | `src-gpui/src/ui/workspace.rs`、`workspace/open_requests.rs`、`workspace/preview_tab.rs` | 文件树单击复用预览标签，双击或编辑后固定。新文件就绪后只替换无修改、无撤销和重做历史的独立预览，保留原位置。文件树悬停卡由 `explorer_preview.rs` 负责 |
| Windows 组合标签 | `src-gpui/src/ui/workspace/comparison.rs`、`comparison_ui.rs`、`comparison_close.rs`、`comparison_drag.rs`、`comparison_layout.rs` | 展示项与文档会话分离；双文档焦点、标签/成员拖放、批量关闭、跨窗归属移交及按需恢复 |
| 普通工作区恢复 | `src-gpui/src/ui/workspace/comparison_layout.rs`、`comparison_close.rs`、`folder_workspace.rs`、`workspace.rs` | 三平台记录标签顺序、活动文档、模式、选区、阅读位置及文件夹；关闭时保留草稿，未命名草稿随目录切换，已有文件的修改随原目录恢复；默认启动恢复上次一起退出的窗口和布局，可在「设置 → 通用 → 启动时」选择「打开主页」（精简模式为「新建文件」），文件启动复用或追加并激活指定标签；macOS／Linux 将组合记录展开，沿用有界清单与按需恢复 |
| 编辑收尾与文档切换 | `src-gpui/src/ui/workspace/document_transition.rs`、`nomo_mark/workspace_host.rs`、`nomo_mark/object_ui.rs` | 组字和对象草稿收尾、确认后继续切换或关闭；单个待执行意图、临时订阅，无正文镜像或轮询 |
| 右下角控件 | `src-gpui/src/ui/workspace/status.rs` | 缩放、统计、格式检查和锁图标各自显隐，隐藏时清理对应弹层状态；发布可见控件范围供搜索面板和右侧大纲避让；切换编辑锁先收尾输入 |
| Markdown 格式检查 | `src-gpui/src/text_document/markdown_lint/`、`markdown_session/lint.rs`、`nomo_mark/markdown_lint.rs`、`ui/workspace/markdown_lint.rs` | 固定修订的原生只读规则扫描；默认／宽松规则、注释作用域、按字节定位的有界诊断；活动文档调度、取消及超预算跳过，不修改正文 |
| Markdown Mini 小窗 | `src-gpui/src/ui/workspace/mini.rs`、`ui/mini.rs`、`ui/mini/{native,bounds_motion}.rs`、`ui/mini/native/`、`nomo_mark/window_panes.rs` | Windows 原地小窗在当前屏幕按 DPI 恢复大小或最大化，同屏共用进度收放；macOS 原生操作在 GPUI 更新借用外执行，X11 等待窗口管理器确认，Wayland 使用受限紧凑模式；原地 Mini 复用窗口，Windows 标签菜单也可将原会话弹出并按原工作区收回，任务按代次失效 |
| 小窗文件切换 | `src-gpui/src/ui/mini/{folder,tabs}.rs`、`ui/workspace/mini/files.rs`、`ui/workspace/mini/files/view.rs`、`ui/workspace/mini.rs` | 点击文件夹浏览或搜索项目文件，点击文件名按普通标签顺序切换文档，同名时补充目录。两个入口共用点击开关，点列表外收起，保留正文点击和顶栏拖动。切换时复用工作区的打开队列、文档会话和输入收尾流程，各标签分别恢复原编辑模式 |
| 打开耗时采样 | `src-gpui/src/open_profile.rs`、`ui/workspace.rs`、`nomo_mark/view.rs` | 显式启用；记录会话、首窗口、首帧和语义恢复，不记录正文或路径 |
| 帧耗时采样 | `src-gpui/src/frame_profile.rs`、`ui/workspace.rs`、`scripts/gen-perf-doc.py` | `NOMO_FRAME_PROFILE` 显式启用；有界样本、帧耗时与按键上屏的中位数／p95，固定种子百万字样本 |
| 原生自动化测试 | `test-lab/runner/`、`scripts/automation/run.mjs`、`src-gpui/src/automation.rs`、`ui/workspace/automation.rs`、`nomo_mark/automation.rs` | 独立 automation feature、隔离文件 RPC、正式编辑入口和有界诊断；固定语料、Windows 进程采样与 Release 报告，详见 `test-lab/README.md` |
| 打开体验采样 | `test-lab/runner/opening.mjs`、`opening-capture.cs`、`opening-capture.ps1` | 显式 `opening` 命令；前台桌面像素、首屏资源及真实按键回显，短时有界采样与独立汇总，不影响普通产品构建 |
| 文件树 | `src-gpui/src/ui/file_tree.rs`、`ui/path_drag.rs`、`ui/tree_drag.rs`、`ui/workspace/explorer.rs`、`explorer_ui.rs`、`explorer_label.rs`、`explorer_preview.rs`、`explorer_preview/content.rs`、`explorer_actions.rs`、`explorer_search.rs`、`explorer_delete.rs` | 目录快照预算、隐藏窗口时暂停扫描并在恢复后补扫、虚拟滚动、名称省略、交互和键盘搜索；悬停卡只读当前会话或本地文件的前 8 KiB，显示纯文本摘要、修改时间与大小，移出或滚动时取消；主页／侧栏共用拖放预览、插入让位与整组落点，重命名与文件移动同步会话，删除协调跨窗标签与草稿 |
| 标题栏和菜单 | `src-gpui/src/ui/chrome.rs`、`ui/chrome/view_menu.rs`、`ui/window_chrome.rs`、`ui/window_chrome/` | 主窗口、设置和全局搜索共用 Windows／Linux 标题栏按钮；Linux 按实际窗口装饰处理拖动、缩放和系统回退；应用内菜单和 macOS 系统菜单共用显示菜单分组 |
| NomoMark 正式文档宿主 | `src-gpui/src/nomo_mark/document_host.rs`、`workspace_host.rs`、`save_dialog.rs`、`save_dialog_windows.rs` | 每标签窗口生命周期、控件事件、正式错误恢复；保存框按当前目录和首个 H1 提供默认值，不持有全文。Windows 原生保存框支持 Markdown 和所有文件类型 |
| 文档元数据入口 | `src-gpui/src/nomo_mark/metadata_commands.rs`、`object_ui.rs` | 按需加载文首、已有属性原位编辑、缺少时通过主会话插入模板；复用窗口预算、取消与撤销历史 |
| NomoMark 剪贴板 | `src-gpui/src/clipboard.rs`、`clipboard_rich.rs`、`clipboard_images.rs`、`clipboard_{native,macos,linux,x11}.rs`、`nomo_mark/clipboard_content.rs`、`nomo_mark/clipboard_fragment.rs`、`nomo_mark/html_style.rs`、`session_actions.rs` | 三平台局部及跨窗口语义复制、可配置的可读文本／Markdown、HTML 与有界内部片段、独立 Markdown 复制、受限 HTML 粘贴及有界图片输入；成功写入后才删除原文，跨窗口输出限制 64 MiB；非 Windows 所有者按需创建并在退出时释放 |
| 共享编辑动作与保存前快照 | `src-gpui/src/editor.rs`、`snapshots.rs` | 正式与开发入口共用动作、视图模式及快照策略；各活动控件注册自身键位，不保留旧 Buffer/EditorView |
| 块索引测试文档 | `src-gpui/src/document/mod.rs`、`markdown/blocks.rs` | 仅在测试构建中提供内存文档夹具，保留增量结构编辑的既有验证 |
| Markdown 渲染 | `src-gpui/src/markdown/` | 块结构、行内标记、当前窗口代码布局 |
| 跨行代码高亮 | `src-gpui/src/markdown/code_highlight.rs`、`highlight.rs`、`nomo_mark/source_view.rs` | syntect／two-face 的 Oniguruma 后端，代码卡片与源码视图共用；按需语法库、8 MiB／120 项 LRU 和局部解析预算 |
| 表格宽度与内容适配 | `src-gpui/src/nomo_mark/table_widths.rs`、`src-gpui/src/markdown/table_layout.rs`、`layout.rs`、`kp.rs` | 编辑与重开共用按内容分配。短列按需、长列均分；删除停手后收窄、组字时稳住列线。各列最低可读宽度放不下才表内滚动；HTML 显式列宽、跨格、图片和公式按最终空间排版 |
| 代码块原位编辑与语言选择 | `src-gpui/src/nomo_mark/code_blocks.rs`、`code_ui.rs`、`code_projection.rs`、`code_viewport_ui.rs`、`src-gpui/src/markdown/code_layout.rs`、`src-gpui/src/text_document/markdown_session/code_view.rs` | 主会话局部输入与围栏保护；按同一围栏合并分片显示、可配置预览行数，固定原始行号、块内滚动、头部复制／按实际限高展开／自动换行／语言选择；换行与展开只改显示，会话内按不可变片段保存有界状态并同步双栏，历史切换后恢复，无代码草稿或独立历史 |
| 文档审阅批注 | `src-gpui/src/reviews.rs`、`reviews/markdown.rs`、`review_action.rs`、`text_document/markdown_session/review.rs`、`nomo_mark/review_host.rs`、`ui/workspace/reviews.rs`、`ui/workspace/review_popup.rs`、`ui/workspace/review_list.rs`、`ui/text_field/multiline.rs`、`document_export/pdf_reviews.rs` | 编辑器设置 `reviewsEnabled` 默认关闭，隐藏批注界面，保留已有批注。文末用 Markdown 链接引用定义保存意见和定位摘要，不另存原文，选区随会话修订、撤销、保存和恢复。段旁气泡按可见片段绘制，和可拖动收起的批注列表共用草稿。点击外部确认，Esc 放弃。工具栏按当前文档显示批注入口，视图菜单按状态浏览。文件菜单可导出无批注 Markdown，导出 PDF 时仅勾选“包含批注”才写入原生便签与高亮 |
| 行内注释标签与原位编辑 | `src-gpui/src/nomo_mark/comments.rs`、`object_ui.rs` | 跟随主题主色的完整注释，按正文或单元格宽度折行，支持原位输入；局部草稿按会话确认，IME 收尾后提交，关闭释放输入控件 |
| HTML 容器与属性卡片 | `src-gpui/src/nomo_mark/html_table.rs`、`front_matter.rs`、`object_ui.rs` | 安全 HTML 文本及实体映射、Details 标题边界；Front Matter 字段摘要、块注释完整预览与原位草稿；仅解析当前窗口，不重写未知属性 |
| 文字布局与 KP | `src-gpui/src/layout.rs`、`layout/bidi.rs`、`kp.rs`、`kp/hyphenation.rs`、`resources/hyph-en-us.tex` | GPUI 塑形、混排文字的逐行视觉顺序与字素命中、有界 KP 求解、按需英文 Liang 断词、悬挂标点与虚拟连字符几何；保留原文字节身份，字典不缓存用户词语 |
| 图片查看器 | `src-gpui/src/nomo_mark/object_ui.rs`、`nomo_mark/image_gallery.rs` | 双击后按当前版本分窗口收集图片位置和地址，按正文顺序翻图、缩放和平移；关闭即取消收集和释放列表 |
| 图片／公式／图表 | `src-gpui/src/images.rs`、`embedded_images.rs`、`images/{gif,animation,animation_visibility_windows}.rs`、`embeds.rs`、`embeds_native.rs`、`nomo_mark/resource_lifecycle.rs` | 本地／HTTP(S)／内嵌 Base64 图片解码预检、有限任务队列、失败与位图预算、CPU／atlas 淘汰；GIF 首帧优先、流式合成与两帧预读、可见绘制驱动循环、Windows 全遮挡时暂停动图、静态降级提示；关闭文档按其他窗口与后台标签的有界资源键回收，旧异步请求失效；无视图 SVG 管线供编辑器、导出和 Quick Look 共用 |
| macOS Quick Look | `src-gpui/macos-quick-look/`、`src-gpui/src/quick_look.rs`、`quick_look_model.rs`、`scripts/build-macos-quick-look.sh` | 按需沙箱预览扩展，AppKit 原生排版、内嵌图片和用户选定目录的相对图片；正文 1 MiB、可取消串行渲染、有限图片和增强结果，关闭释放；无编辑会话、网络或 WebView |
| 公式字体回退 | `src-gpui/src/math_fallback.rs`、`vendor/latex-rust/NOMO-PATCH.md` | 固定版 TeX 引擎扩展缺字接口，系统字体度量及轮廓参与正常排版；缓存只活到单次公式完成，复用现有位图缓存 |
| 主题、动效与平台字体 | `src-gpui/src/theme.rs`、`theme_catalog.rs`、`resources/color-themes.json`、`src-gpui/src/ui/motion.rs` | 四套原版主题、有限用户主题目录及 JSON 导入／导出；同明暗配色与字体变更也失效可见区布局，图表配色与正文字体进入共享缓存键；图表测量、位图、预览和导出共用字体选择 |
| 配置与设置窗口 | `src-gpui/src/settings.rs`、`ui/settings_schema.rs`、`ui/settings_window.rs`、`ui/settings_pages.rs`、`ui/settings_fonts.rs` | 设置分区（快捷键和云端独立）、文档导航布局、主题导入／导出、从本机字体中搜索选用或恢复主题、图片策略；按原有配置原子保存 |
| 文件管理器定位 | `src-gpui/src/ui/file_manager.rs` | 文件树、文档标签和本地图片共用定位入口。Windows 在后台线程解析路径并选中条目，失败时通过界面提示 |
| Windows 文件集成 | `src-gpui/src/windows_integration.rs`、`ui/settings_pages.rs`、`src-gpui/windows-shell-extension/`、`scripts/msix/`、`scripts/packaging/{open-with.nsh,msix/}` | NSIS／ZIP 的当前用户默认应用候选与经典右键菜单；MSIX 的原生 IExplorerCommand、新式菜单与包内启停标记；注册／卸载按副本或包身份核对 |
| 自定义快捷键 | `src-gpui/src/ui/shortcuts.rs`、`ui/settings_shortcuts.rs`、`ui/mod.rs` | 76 项命令、轻量分组列表、固定搜索筛选与按需编辑浮层，每命令最多 3 个键位及作用域冲突校验；保留旧配置，平台覆盖独立保存；提交后替换有限键表，菜单、右键与工具栏共用实际提示 |
| 全局搜索 | `src-gpui/src/ui/workspace/global_search.rs`、`global_search/{scan,render}.rs`、`text_document/workspace_search.rs` | 独立搜索窗口、分组虚拟列表、目录递归或打开标签范围；后台分块搜索编辑快照与磁盘文件，有界片段和总数分离，打开后按上下文校验原文位置，与文档内查找共用按可见性定位和命中行高亮 |
| UI 原件与图标 | `src-gpui/src/ui/components.rs`、`popup.rs`、`icon_assets.rs`、`text_field.rs` | 静态 SVG 内嵌、按钮、菜单、输入框；弹层按触发边界测量、翻转、限高和入场动画 |
| 确认框与短提示 | `src-gpui/src/ui/dialogs.rs`、`dialogs/{compact,secondary}.rs`、`dialogs/secondary/update.rs`、`toast.rs` | 文件、草稿、窗口选择和软件更新的紧凑弹窗与键盘焦点，主页和 WebDAV 复用样式，单条有界 Toast，系统文件选择器保持原生 |
| 应用弹窗业务与更新 | `src-gpui/src/ui/workspace/application_dialogs.rs`、`open_requests.rs`、`recovery_ui.rs`、`ui/tray.rs`、`ui/tray/windows.rs`、`ui/updates.rs`、`ui/updates/{notice,installer,install_ui}.rs`、`ui/updates/installer/{windows,macos,linux}.rs` | 有界打开队列、跨窗口归属和恢复列表；Windows 应用级托盘、macOS／X11 关闭到托盘（原生 Wayland 暂不支持）、官方优先且 gh-proxy 回退的 Release 元数据、MSIX Store 入口；共享安装包延迟竞速、SHA-256、进度和取消，Windows NSIS 与 macOS 退出后同卷替换分别适配；Linux 核对官方摘要与 DEB/RPM 包归属，PackageKit 授权安装后可经正常关闭流程重启 |
| 快捷插入 | `src-gpui/src/nomo_mark/quick_insert.rs`、`quick_insert_view.rs`、`quick_insert_host.rs`、`src-gpui/src/ui/quick_insert.rs` | 语义区真实输入触发；14 类／41 种样式，宿主浮层、原子局部事务和过期选择器保护；不持有全文 |
| 图片导入与上传 | `src-gpui/src/image_import.rs`、`image_upload.rs`、`src-gpui/src/nomo_mark/image_properties.rs` | 文件选择、粘贴及拖放共用本地复制策略（含自定义路径）／内嵌 Base64／PicGo Server／Core；有界串行预检、SHA-256 短名及完整内容核对、无覆盖发布、临时文件清理、取消、超时及过期落点保护；沿用共享解码与缓存预算 |
| NomoMark 协议与局部状态 | `src-gpui/src/nomo_mark/protocol.rs`、`host.rs`、`interaction.rs` | 窗口事务、乐观确认、组字和回收门禁 |
| NomoMark 解析与编辑命令 | `src-gpui/src/nomo_mark/parse.rs`、`dialect.rs`、`commands.rs`、`editing_rules.rs`、`inline_commands.rs`、`list_commands.rs` | 语义结构、原文坐标、尾部输入落点、Details／标题键盘规则和局部补丁 |
| 光标、选区与拖放 | `src-gpui/src/text_boundary.rs`、`ui/caret.rs`、`ui/text_drag.rs`、`ui/text_field/`、`nomo_mark/selection_drag.rs`、`drag_host.rs`、`text_transfer.rs`、`keyboard_session.rs` | 复用字素与词边界、光标闪烁和越界滚动。正文由宿主持有唯一活动选区，在已挂载片段同步高亮。文字搬移在同一版本提交一次事务，普通输入框只处理纯文本 |
| NomoMark 视图与对象 | `src-gpui/src/nomo_mark/view.rs`、`composition.rs`、`source_view.rs`、`paint.rs`、`object_ui.rs`、`table.rs`、`html_table.rs`、`table_inline.rs` | 键鼠、IME、跨窗口临时组字、两种表格共用对象边界、图像与对象交互 |
| 表格交互与结构控件 | `src-gpui/src/nomo_mark/table_insert.rs`、`table_controls.rs`、`table_clipboard.rs`、`node_controls.rs` | 工具栏与快捷菜单共用容器内插表；基于实际单元格几何的行列按钮、尺寸选择、矩形选区；标题、代码语言、Callout、Details、脚注及卡片控件；不创建第二套编辑模型 |
| 编辑区右键菜单与图片控件 | `src-gpui/src/nomo_mark/context_menu.rs`、`context_menu_ui.rs`、`context_image.rs`、`image_controls.rs` | 按正文、选区、链接及对象生成菜单，支持内置搜索过滤与侧边实时预览卡；关闭即释放输入框与状态。图片悬浮宽度按钮复用可见位图几何、局部属性事务和撤销历史 |
| 正文行号与左侧选段 | `src-gpui/src/nomo_mark/line_numbers.rs`、`window_panes.rs`、`viewport_ui.rs`、`view.rs`、`gutter_selection.rs`、`src-gpui/src/text_document/structure_index/parser.rs` | 正文行号默认关闭，与代码块行号独立。单栏语义编辑结合结构索引和排版结果连续编号，计入主动空段，跳过段间分隔和自动折行。源码及双栏两侧均显示 Markdown 源码行号。语义编辑单击左侧选段，源码模式单击行号选行，拖选复用正文事件 |
| 链接编辑与导航 | `src-gpui/src/nomo_mark/link_edit.rs`、`link_selection.rs`、`link_display.rs`、`link_target.rs`、`document_host.rs`、`src-gpui/src/ui/workspace.rs` | 局部链接弹层、按选区拆分／合并链接、可读地址与源码映射、本地 Markdown 标签／锚点导航、白名单附件后台预检及系统打开，正文仍按窗口加载 |
| 脚注悬停预览 | `src-gpui/src/nomo_mark/footnote_preview.rs`、`workspace_queries.rs` | 共享结构索引定位，最多读取 8 KiB／显示 360 字；提示关闭、文档隐藏和后续悬停取消旧请求 |
| 键盘与局部资源失效 | `src-gpui/src/nomo_mark/keyboard.rs`、`keyboard_session.rs`、`navigation.rs`、`resources.rs` | 按词、行、文档与翻页动作；有界跨窗查询；按资源依赖失效，无全文镜像 |
| 连续窗口与预算 | `src-gpui/src/nomo_mark/native_port.rs`、`session_actions.rs`、`session_window.rs`、`viewport_ui.rs`、`viewport_model.rs`、`resident_budget.rs`、`src-gpui/src/text_document/structure_index/store.rs`、`table_scan.rs`、`code_scan.rs` | 正式/开发共用会话连接、按源映射分页读取块摘要并增量分组、未索引尾部估算占位与阅读锚点、大编辑重分配、表格和围栏的语义续页、对象窗口、失败重试、预取、回收和驻留预算 |
| 同会话单栏/双栏 | `src-gpui/src/nomo_mark/window_panes.rs`、`src-gpui/src/ui/workspace/outline.rs` | 按需 Pane、唯一输入控件、全局导航、局部窗口同步、模式/历史阅读锚点与取消，不持有完整正文/历史。单栏按编辑区百分比排正文；右侧大纲随编辑区自动调宽，也可拖边并保存宽度。正文按实际宽度和留白避让，浮层按顶边到安全底边限高，左栏大纲不参与正文偏移；两种容器共用分页、折叠、定位和章节拖动 |
| 页面全文查询 | `src-gpui/src/nomo_mark/workspace_queries.rs`、`search_highlights.rs` | 后台搜索分页、全文统计、大纲（`outline_queries.rs`）；隐藏大纲取消查询并保留有界标题分页，重新展开复用同修订缓存，过期时后台更新；按文档保留磁盘折叠投影，关闭会话释放；查找与批量替换独立调度，按文档校验请求身份与修订 |
| 应用界面语言 | `src-gpui/src/ui/toolbar_i18n.rs`、`resources/app-locales.json`、`resources/markdown-lint-locales.json`、`main.rs`、`settings.rs` | 五种语言与系统语言、稳定消息键及延迟解析；菜单、托盘与已缓存提示跟随界面语言，用户内容及底层错误原文不翻译 |
| 工具栏文档命令与语言 | `src-gpui/src/nomo_mark/toolbar_commands.rs`、`toolbar_global.rs`、`semantic_selection.rs`、`semantic_global.rs`、`toc_update.rs`、`src-gpui/src/ui/toolbar_i18n.rs`、`src-gpui/resources/toolbar-locales.json` | 脚注和目录分页、派生事务、跨窗口语义补丁、五种界面语言；按需和预算内处理 |
| 开发界面 | `src-gpui/src/nomo_mark/demo.rs`、`development_ui.rs` | feature 只控制开发入口和调试工具条 |
| 文档导出与打印 | `src-gpui/src/document_export.rs`、`document_export/{html,resources,remote,model,media,layout,pdf,pdf_fonts,png,word}.rs`、`document_export/pdf_fonts/raster.rs`、`document_export/html/{outline.rs,outline.css}`、`ui/workspace/{export,print}.rs`、`ui/workspace/print/` | 固定修订及单个可取消任务。打印按浅色 PDF 分页。Windows 的 PrintManager 按需请求预览页，`src-gpui/src/windows_print_security.rs` 在关闭 UAC 的高完整性进程中为系统打印包设置本机回调权限，尊重已有 COM 访问策略，预览与输出共用纸张和可打印区域布局。macOS 由 PDFKit 打印任务在文档窗口内显示 AppKit 预览。Linux 通过 X11／Wayland 父窗口调用打印 portal，按 PDF 文件输出设置生成所选页面；HTTP(S) 图片有界下载并内嵌，HTML 流式输出，可按次勾选「包含文档大纲」，根据实际输出的标题生成离线导航。PDF、PNG 与 Word 复用媒体。PDF 和 PNG 共用字形与表格排版，PNG 按 1080 px 宽分带绘制，超长文档按内容拆图，续图不覆盖同名文件。PDF 嵌入字体分页，Word 原生 OOXML，原子发布前复核取消 |
| 云端工作区 | `src-gpui/src/webdav.rs`、`webdav/{offline,sync}.rs`、`webdav/sync/names.rs`、`ui/settings_webdav.rs`、`ui/workspace/status.rs` | 稳定虚拟路径绑定凭据、草稿与本机文件夹；离线位置迁移、首次全量下载、SQLite 同步基线及变更、冲突副本、删除与右下角进度。正文保存到本机，网络操作由后台工作区任务负责。 |
| 外部文件变更策略 | `src-gpui/src/ui/workspace/application_dialogs.rs`、`text_document/markdown_session/external.rs` | 干净文档按偏好自动重载／覆盖／忽略；本地修改和删除仍显式选择，忽略继续阻止普通保存，覆盖校验检测令牌；Mini 返回后处理延迟冲突 |
| 文档会话与保存 | `src-gpui/src/text_document/mod.rs`、`markdown_session.rs`、`markdown_session/{paths,rename,external,recovery,toc}.rs`、`markdown_codec.rs`、`markdown_history.rs` | PieceTree、磁盘正文与历史、快照、保存及重命名事务；Windows 虚拟卷无法返回标准路径时沿用绝对路径，文件身份不足时在覆盖前校验内容；会话编辑锁保护正文事务、历史、批量替换和章节移动；外部身份复核、进程租约和原会话按需恢复 |
| 结构索引／搜索／统计 | `src-gpui/src/text_document/structure_index/`、`markdown_search/`、`writing_stats/` | `service.rs` 管理未完成的索引和已提交区间，`block_row.rs` 编码块摘要与可选详情，`cold.rs` 在容量紧张时将简单段落合并存储并按需还原。统计映射超过预算时只保留段计数、引用和图片范围，改选按需重算端部。整篇替换直接按新内容校准标题，发布、取消和关闭时由 `structure_index/reclaim.rs` 按块和标题锚点的引用范围分批回收派生页 |
| 编码、文件写入、格式模板 | `src-gpui/src/models.rs`、`file_system.rs`、`file_system/desktop.rs`、`markdown_templates.rs` | 编码定义、原子替换、显式模板来源。Windows 本地 NTFS 桌面根目录的已有文档优先用同名硬链接替换，保留图标位置。其他位置和不支持硬链接的卷沿用原保存流程 |
| Emoji 加载 | `src-gpui/src/nomo_mark/native_emoji.rs`、`ui/emoji_picker.rs` | 按需加载；固定版本 JSON、哈希、虚拟列表和原有缓存预算 |
| 策略和既有语料 | `src-gpui/resources/` | 策略 JSON、搜索与结构样本 |
| 应用资源 | `src-gpui/assets/`、`src-gpui/build.rs` | SVG、图标、Windows manifest／版本资源 |
| 打包 | `scripts/package-windows.ps1`、`package-macos.sh`、`package-linux.sh`、`msix/Build-Msix.ps1`、`packaging/` | Windows x64 环境初始化、三平台原生包与产物目录组装。Windows NSIS 通过 `ui/tray/windows.rs` 请求目标进程正常退出，在覆盖前确认降级，升级时保留桌面快捷方式的选择。Linux 通过格式参数分别打包 DEB／RPM。独立 MSIX 审阅包保留原包身份并校验 EXE／DLL／资源，不自动安装或签名 |
| 原生 CI 与发布 | `.github/workflows/{ci,native-build,release,pr-preview,pr-merged}.yml`、`scripts/{verify-release.py,cleanup-pr-preview.sh}` | 日常三平台检查；手动验证六类资产；同仓库 PR 以 `pre-<源分支>` 发布预览，合并或关闭时清理对应预览 Release、标签和构建产物；PR 合并不自动发版，仅用户推送匹配版本及发布说明的标签触发正式发布、Homebrew 和下载站同步 |

检查入口：`cargo check --locked --bin nomo`、`cargo build --locked --release --bin nomo`。NomoMark 开发入口附加 `--features nomo-mark-demo`；定向测试为 `cargo test --locked --release --features nomo-mark-demo --bin nomo <过滤条件>`。

平台打包和实机验收见 `docs/native-build.md`；历史结果见 `docs/archive/`，不得作为当前验证证据。
