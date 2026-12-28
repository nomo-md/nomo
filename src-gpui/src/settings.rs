//! 应用设置（GPUI 全局状态）与持久化。
//!
//! 设置与 Web 桌面版、MyGo 原生版共用同一份配置文件
//! `~/Library/Application Support/com.nomo.desktop/config.json` 的 `app.settings` 段：
//! 每项为 `{ key, value_json, updated_at }`，键名与取值格式与 Web 版 `AppPreferences` 一致，
//! 因此在任一版本里修改的偏好对其他版本同样可见。
//!
//! 写入只更新被修改的键：每次都重新读取文件再合并，保留其他版本写入的未知字段，
//! 并先写临时文件再原子替换，避免与 Web 版并发写入时损坏文件。

use crate::layout::{self, Wrap};
use crate::theme::{self, Metrics, Theme};
use gpui::{App, Global};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum EditorMode {
    Semantic,
    Source,
    Split,
}

/// 文档辅助导航的位置；不改变编辑模式或文档会话。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DocumentNavigationLayout {
    #[default]
    RightOutline,
    LeftTabs,
    LeftSplit,
}

/// 工作区左侧文件树同级排序。名称模式沿用已保存的手动顺序。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FileTreeSort {
    #[default]
    Name,
    ModifiedDescending,
    ModifiedAscending,
}

impl FileTreeSort {
    pub(crate) fn setting_value(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::ModifiedDescending => "modified-desc",
            Self::ModifiedAscending => "modified-asc",
        }
    }
}

/// 主题模式：默认跟随系统外观（与 Web 版 `themeMode: 'system'` 一致）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StatsMetric {
    Lines,
    Words,
    VisibleChars,
    Chars,
}

pub(crate) const HOME_VIEW: &str = "homeView";
pub(crate) const HOME_FOLDER_ROWS: &str = "homeFolderRows";
pub(crate) const INTERFACE_LAYOUT_PROMPT_SHOWN: &str = "interfaceLayoutPromptShown";

// 旧版分页面保存。时间精度只有秒，时间相同时优先用主页的选择。
fn legacy_home_view(stored: &serde_json::Map<String, Value>) -> Option<Value> {
    ["homeRecentView", "homeFoldersView", "homeFavoritesView", "homeArchiveView", "homeSearchView"]
        .into_iter()
        .filter_map(|key| {
            let record = stored.get(key)?;
            let view: String = serde_json::from_str(record.get("value_json")?.as_str()?).ok()?;
            let time = record.get("updated_at").and_then(Value::as_u64).unwrap_or_default();
            matches!(view.as_str(), "list" | "cards").then_some((time, key == "homeRecentView", view))
        })
        .max_by_key(|(time, recent, _)| (*time, *recent))
        .map(|(_, _, view)| Value::String(view))
}

/// Web 版 `DEFAULT_APP_PREFERENCES` 中 GPUI 版会读写的键及其默认值。
pub fn default_value(key: &str) -> Value {
    match key {
        "themeMode" => json!("system"),
        "colorThemeId" => json!("nomo-default"),
        "shortcutPreferences" => crate::ui::shortcuts::defaults(),
        "uiFontFamily" | "documentFontFamily" | "monoFontFamily" => json!(""),
        "interfaceLanguage" => json!("system"),
        "editorMode" => json!("semantic"),
        "splitViewLayout" => json!("semantic-source"),
        "autoSaveEnabled" => json!(false),
        "autoSaveDelayMs" => json!(1000),
        "createSnapshotBeforeSave" => json!(true),
        "fontSize" => json!(16),
        "lineHeight" => json!(1.75),
        "typographyEnabled" => json!(false),
        "contentWidthPercent" => json!(60),
        "documentLineNumbersVisible" => json!(false),
        "reviewsEnabled" => json!(false),
        HOME_VIEW => json!("list"),
        HOME_FOLDER_ROWS => json!(1),
        "openDefaultBehavior" => json!("ask-every-time"),
        "restoreSessionOnStartup" => json!(true),
        "filePreviewEnabled" => json!(true),
        "respectGitIgnore" => json!(false),
        "openMarkdownReadOnly" => json!(false),
        "closeWindowBehavior" => json!("ask-every-time"),
        "externalFileChangeBehavior" => json!("reload-external"),
        "homeSidebarHidden" | "sidebarHidden" => json!(false),
        "toolbarHidden" => json!(false),
        "compactMode" => json!(false),
        INTERFACE_LAYOUT_PROMPT_SHOWN => json!(false),
        "focusMode" => json!(false),
        "outlineVisible" => json!(false),
        "documentNavigationLayout" => json!("right-outline"),
        "documentNavigationTab" => json!("files"),
        "fileTreeSort" => json!(FileTreeSort::Name.setting_value()),
        "documentNavigationSplitRatio" => json!(0.55),
        "documentNavigationFilesCollapsed" | "documentNavigationOutlineCollapsed" => json!(false),
        "documentSidebarWidth" => json!("auto"),
        "outlinePanelWidth" => json!("auto"),
        "outlinePanelPosition" | "reviewListPosition" => json!({"positioned": false}),
        "writingStatsVisible" | "zoomControlVisible" | "markdownLintIndicatorVisible" | "editLockButtonVisible" => json!(true),
        "writingStatsMetric" => json!("words"),
        "readingTimeVisible" => json!(false),
        "defaultCodeBlockLanguage" => json!("ts"),
        "defaultDiagramType" => json!("flowchart"),
        "zoomPercent" => json!(100),
        "ctrlWheelZoomEnabled" => json!(true),
        "smoothWheelScrolling" => json!(true),
        "outlineDefaultExpandLevel" => json!(2),
        "codeBlockLineNumbersVisible" => json!(true),
        "codeBlockPreviewLines" => json!(24),
        "codeBlockIndent" => json!("spaces-2"),
        "inlineCodeRenderingEnabled" => json!(true),
        "defaultCopyFormat" => json!("readable"),
        "quickInsertEnabled" => json!(true),
        "quickInsertTrigger" => json!("/"),
        "imageHandlingSettings" => crate::image_import::defaults(),
        "markdownLintEnabled" => json!(false),
        "markdownLintRuleSet" => json!("relaxed"),
        "markdownLintInlineEnabled" => json!(true),
        "markdownLintDisabledRules" => json!([]),
        "spellCheckEnabled" => json!(false),
        "spellCheckLanguage" => json!("auto"),
        "spellCheckIgnoreCamelCase" => json!(true),
        "spellCheckIgnoreUppercase" => json!(true),
        "softwareUpdateAutoCheckEnabled" => json!(true),
        "nativeReleaseNotesVersion" => json!(""),
        "webdav" => json!({}),
        "softwareUpdateDismissedVersion" => json!(""),
        _ => Value::Null,
    }
}

#[derive(Clone)]
pub struct Settings {
    /// 原始取值（键为 Web 版偏好名）；只含从文件读到或在本版本修改过的键，缺省时取 `default_value`。
    values: BTreeMap<String, Value>,
    // 以下为由 `values` 派生的类型化字段，在每次修改后统一刷新，热路径直接读取。
    pub theme_mode: ThemeMode,
    pub zoom: f32,
    pub font_size: f32,
    pub line_height: f32,
    pub typography: bool,
    /// 内容宽度占比，0.45–0.9。
    pub content_width_percent: f32,
    pub default_mode: EditorMode,
    /// 分栏时源码在左（`source-semantic`）。
    pub split_source_first: bool,
    pub right_outline_open: bool,
    pub(crate) outline_panel_width: Option<f32>,
    pub document_navigation_layout: DocumentNavigationLayout,
    pub file_tree_sort: FileTreeSort,
    pub show_home_sidebar: bool,
    pub show_sidebar: bool,
    pub show_toolbar: bool,
    pub compact_mode: bool,
    pub focus_mode: bool,
    pub autosave: Option<Duration>,
    pub snapshot_before_save: bool,
    pub ctrl_wheel_zoom: bool,
    pub smooth_wheel_scrolling: bool,
    pub zoom_control_visible: bool,
    pub stats_visible: bool,
    pub markdown_lint_enabled: bool,
    pub markdown_lint_inline: bool,
    pub markdown_lint_disabled_mask: u64,
    pub spell_check_enabled: bool,
    pub spell_check_language: String,
    pub spell_check_ignore_camel_case: bool,
    pub spell_check_ignore_uppercase: bool,
    pub lint_indicator_visible: bool,
    pub edit_lock_button_visible: bool,
    pub stats_metric: StatsMetric,
    pub reading_time: bool,
    pub outline_level: u8,
    pub document_line_numbers: bool,
    pub reviews_enabled: bool,
    pub code_line_numbers: bool,
    pub code_preview_lines: u32,
    /// 代码块中 Tab 插入的缩进文本。
    pub code_indent: &'static str,
    pub inline_code_rendering: bool,
    pub copy_markdown: bool,
    pub default_code_language: String,
}

impl Global for Settings {}

impl Default for Settings {
    fn default() -> Self {
        let mut settings = Self {
            values: BTreeMap::new(),
            theme_mode: ThemeMode::System,
            zoom: 1.0,
            font_size: 16.0,
            line_height: 1.75,
            typography: false,
            content_width_percent: 0.6,
            default_mode: EditorMode::Semantic,
            split_source_first: false,
            right_outline_open: false,
            outline_panel_width: None,
            document_navigation_layout: DocumentNavigationLayout::RightOutline,
            file_tree_sort: FileTreeSort::Name,
            show_home_sidebar: true,
            show_sidebar: true,
            show_toolbar: true,
            compact_mode: false,
            focus_mode: false,
            autosave: None,
            snapshot_before_save: true,
            ctrl_wheel_zoom: true,
            smooth_wheel_scrolling: true,
            zoom_control_visible: true,
            stats_visible: true,
            markdown_lint_enabled: false,
            markdown_lint_inline: true,
            markdown_lint_disabled_mask: 0,
            spell_check_enabled: false,
            spell_check_language: "auto".into(),
            spell_check_ignore_camel_case: true,
            spell_check_ignore_uppercase: true,
            lint_indicator_visible: false,
            edit_lock_button_visible: true,
            stats_metric: StatsMetric::Words,
            reading_time: false,
            outline_level: 2,
            document_line_numbers: false,
            reviews_enabled: false,
            code_line_numbers: true,
            code_preview_lines: 24,
            code_indent: "  ",
            inline_code_rendering: true,
            copy_markdown: false,
            default_code_language: "ts".into(),
        };
        settings.derive();
        settings
    }
}

impl Settings {
    /// 从共享配置文件加载；文件不存在或损坏时使用默认值（不覆盖损坏的文件）。
    pub fn load() -> Self {
        Self::from_config(read_config())
    }

    fn from_config(config: Option<Value>) -> Self {
        let mut settings = Self::default();
        if let Some(Value::Object(stored)) = config.and_then(|config| config.pointer("/app/settings").cloned()) {
            if !stored.contains_key(HOME_VIEW) && let Some(view) = legacy_home_view(&stored) {
                settings.values.insert(HOME_VIEW.into(), view);
            }
            for (key, record) in stored {
                if default_value(&key).is_null() {
                    continue;
                }
                if let Some(value) = record.get("value_json").and_then(Value::as_str).and_then(|raw| serde_json::from_str(raw).ok()) {
                    settings.values.insert(key, value);
                }
            }
        }
        let legacy_zoom_visibility = settings.bool("writingStatsVisible");
        settings.values.entry("zoomControlVisible".into()).or_insert(Value::Bool(legacy_zoom_visibility));
        settings.derive();
        settings
    }

    pub fn value(&self, key: &str) -> Value {
        if let Some(field)=key.strip_prefix("imageHandlingSettings.") {
            return self.value("imageHandlingSettings").get(field).cloned()
                .unwrap_or_else(||crate::image_import::defaults()[field].clone());
        }
        self.values.get(key).cloned().unwrap_or_else(|| default_value(key))
    }

    pub fn bool(&self, key: &str) -> bool {
        self.value(key).as_bool().unwrap_or(false)
    }

    pub fn number(&self, key: &str) -> f64 {
        self.value(key).as_f64().or_else(|| default_value(key).as_f64()).unwrap_or(0.0)
    }

    pub fn interface_language(&self) -> &str {
        self.values.get("interfaceLanguage").and_then(Value::as_str).unwrap_or("system")
    }

    pub fn string(&self, key: &str) -> String {
        self.value(key).as_str().map(str::to_string).unwrap_or_default()
    }

    pub fn metrics(&self) -> Metrics {
        Metrics { zoom: self.zoom, font_size: self.font_size, line_height: self.line_height }
    }

    pub fn wrap(&self) -> Wrap {
        if self.typography { Wrap::KnuthPlass } else { Wrap::Greedy }
    }

    /// 修改一项设置：更新内存、刷新派生字段、写回配置文件并重绘所有窗口。
    pub(crate) fn set_webdav(cx: &mut App, configs: Vec<crate::webdav::Config>) -> std::io::Result<()> {
        let value = json!(configs);
        write_setting("webdav", &value, cx.global::<Settings>().zoom_control_visible)?;
        crate::webdav::activate(configs);
        Self::set_with(cx, "webdav", value, false);
        let library = crate::ui::home::library::shared(cx);
        library.update(cx, |library, cx| library.change(crate::ui::home::library::Change::Refresh, cx));
        Ok(())
    }

    pub fn set(cx: &mut App, key: &str, value: Value) {
        Self::set_with(cx, key, value, true);
    }

    /// `persist` 为假时只更新内存（滑杆拖动过程中），拖动结束再以 `persist = true` 写入文件。
    pub fn set_with(cx: &mut App, key: &str, value: Value, persist: bool) {
        if let Some(field) = key.strip_prefix("shortcutPreferences.") {
            let mut shortcuts = cx.global::<Settings>().value("shortcutPreferences");
            if persist {
                if let Some(stored) = read_config().and_then(|config| config.pointer("/app/settings/shortcutPreferences/value_json").and_then(Value::as_str).and_then(|raw| serde_json::from_str::<Value>(raw).ok())) {
                    if stored.is_object() { shortcuts = stored; }
                }
            }
            if !shortcuts.is_object() { shortcuts = crate::ui::shortcuts::defaults(); }
            if let Some((platform, command)) = field.split_once('.') {
                if !shortcuts[platform].is_object() { shortcuts[platform] = serde_json::json!({}); }
                shortcuts[platform][command] = value;
            } else if field.starts_with("__") && value.is_object() {
                // 恢复当前平台的已知命令，同时保留其它版本写入的未知项。
                if !shortcuts[field].is_object() { shortcuts[field] = serde_json::json!({}); }
                shortcuts[field].as_object_mut().unwrap().extend(value.as_object().unwrap().clone());
            } else { shortcuts[field] = value; }
            return Self::set_with(cx, "shortcutPreferences", shortcuts, persist);
        }
        if let Some(field)=key.strip_prefix("imageHandlingSettings.") {
            let mut image=cx.global::<Settings>().value("imageHandlingSettings");
            // 与其他版本共用配置；局部修改不能覆盖其刚写入的上传或清理字段。
            if persist {
                if let Some(stored)=read_config().and_then(|config|config.pointer("/app/settings/imageHandlingSettings/value_json").and_then(Value::as_str).and_then(|raw|serde_json::from_str::<Value>(raw).ok())) {
                    if stored.is_object(){image=stored;}
                }
            }
            if !image.is_object(){image=crate::image_import::defaults();}
            image[field]=value;
            return Self::set_with(cx,"imageHandlingSettings",image,persist);
        }
        if key == "reviewsEnabled" && cx.global::<Settings>().reviews_enabled && value.as_bool() != Some(true)
            && !crate::ui::workspace::Workspace::prepare_disable_reviews(cx) {
            return;
        }
        let settings = cx.global_mut::<Settings>();
        let changed = settings.value(key) != value;
        if !changed && !persist {
            return;
        }
        settings.values.insert(key.to_string(), value.clone());
        settings.derive();
        if persist {
            if let Err(error) = write_setting(key, &value, settings.zoom_control_visible) {
                eprintln!("保存设置 {key} 失败：{error}");
            }
        }
        if !changed {
            return;
        }
        if key == "shortcutPreferences" { crate::ui::reload_key_bindings(cx); crate::set_menus(cx); }
        if key == "interfaceLanguage" { crate::set_menus(cx); cx.defer(crate::ui::workspace::refresh_interface_locales); }
        if key == "reviewsEnabled" { crate::set_menus(cx); }
        if key == "filePreviewEnabled" && value.as_bool() == Some(false) { cx.defer(crate::ui::workspace::Workspace::pin_preview_tabs); }
        if key == "respectGitIgnore" { cx.defer(crate::ui::workspace::Workspace::refresh_gitignore_preference); }
        if matches!(key, "documentFontFamily" | "monoFontFamily") { theme::set_font_overrides(cx); }
        // 影响排版结果的设置需要让文本与块布局缓存失效。
        if matches!(key, "documentFontFamily" | "monoFontFamily" | "codeBlockLineNumbersVisible" | "codeBlockPreviewLines" | "inlineCodeRenderingEnabled") {
            layout::bump_generation();
        }
        if matches!(key, "themeMode" | "colorThemeId") {
            // 窗口事件回调内窗口仍被借用，等当前事件结束后再读取系统外观。
            cx.defer(|cx| {
                let appearance = cx.windows().first().and_then(|window| window.update(cx, |_, window, _| window.appearance()).ok());
                if let Some(appearance) = appearance {
                    Theme::apply(appearance, cx);
                }
            });
        }
        cx.refresh_windows();
    }

    pub fn toggle(cx: &mut App, key: &str) {
        let current = cx.global::<Settings>().bool(key);
        Settings::set(cx, key, json!(!current));
    }

    fn derive(&mut self) {
        self.theme_mode = match self.string("themeMode").as_str() {
            "light" => ThemeMode::Light,
            "dark" => ThemeMode::Dark,
            _ => ThemeMode::System,
        };
        self.zoom = (self.number("zoomPercent") as f32 / 100.0).clamp(0.6, 2.0);
        self.font_size = (self.number("fontSize") as f32).clamp(12.0, 28.0);
        self.line_height = (self.number("lineHeight") as f32).clamp(1.2, 2.4);
        self.typography = self.bool("typographyEnabled");
        self.content_width_percent = (self.number("contentWidthPercent") as f32 / 100.0).clamp(0.3, 1.0);
        self.default_mode = match self.string("editorMode").as_str() {
            "source" => EditorMode::Source,
            "split" => EditorMode::Split,
            _ => EditorMode::Semantic,
        };
        self.split_source_first = self.string("splitViewLayout") == "source-semantic";
        self.right_outline_open = self.bool("outlineVisible");
        self.outline_panel_width = self.value("outlinePanelWidth").as_f64().map(|width| width as f32);
        self.document_navigation_layout = match self.string("documentNavigationLayout").as_str() {
            "left-tabs" => DocumentNavigationLayout::LeftTabs,
            "left-split" => DocumentNavigationLayout::LeftSplit,
            _ => DocumentNavigationLayout::RightOutline,
        };
        self.file_tree_sort = match self.string("fileTreeSort").as_str() {
            "modified-desc" => FileTreeSort::ModifiedDescending,
            "modified-asc" => FileTreeSort::ModifiedAscending,
            _ => FileTreeSort::Name,
        };
        self.show_home_sidebar = !self.bool("homeSidebarHidden");
        self.show_sidebar = !self.bool("sidebarHidden");
        self.show_toolbar = !self.bool("toolbarHidden");
        self.compact_mode = self.bool("compactMode");
        self.focus_mode = self.bool("focusMode");
        self.autosave = self.bool("autoSaveEnabled").then(|| Duration::from_millis(self.number("autoSaveDelayMs").clamp(300.0, 60_000.0) as u64));
        self.snapshot_before_save = self.bool("createSnapshotBeforeSave");
        self.ctrl_wheel_zoom = self.bool("ctrlWheelZoomEnabled");
        self.smooth_wheel_scrolling = self.bool("smoothWheelScrolling");
        self.zoom_control_visible = self.bool("zoomControlVisible");
        self.stats_visible = self.bool("writingStatsVisible");
        self.markdown_lint_enabled = self.bool("markdownLintEnabled");
        self.markdown_lint_inline = self.bool("markdownLintInlineEnabled");
        self.markdown_lint_disabled_mask =
            crate::text_document::markdown_lint::parse_disabled_mask(&self.value("markdownLintDisabledRules"));
        self.spell_check_enabled = self.bool("spellCheckEnabled");
        self.spell_check_language = self.string("spellCheckLanguage");
        self.spell_check_ignore_camel_case = self.bool("spellCheckIgnoreCamelCase");
        self.spell_check_ignore_uppercase = self.bool("spellCheckIgnoreUppercase");
        self.lint_indicator_visible = self.markdown_lint_enabled && self.bool("markdownLintIndicatorVisible");
        self.edit_lock_button_visible = self.bool("editLockButtonVisible");
        self.stats_metric = match self.string("writingStatsMetric").as_str() {
            "lines" => StatsMetric::Lines,
            "visibleChars" => StatsMetric::VisibleChars,
            "chars" => StatsMetric::Chars,
            _ => StatsMetric::Words,
        };
        self.reading_time = self.bool("readingTimeVisible");
        self.outline_level = (self.number("outlineDefaultExpandLevel") as u8).clamp(1, 6);
        self.code_preview_lines = self.value("codeBlockPreviewLines").as_u64()
            .and_then(|n| u32::try_from(n).ok()).filter(|&n| n == 0 || n >= 3).unwrap_or(24);
        self.document_line_numbers = self.bool("documentLineNumbersVisible");
        self.reviews_enabled = self.bool("reviewsEnabled");
        self.code_line_numbers = self.bool("codeBlockLineNumbersVisible");
        self.code_indent = match self.string("codeBlockIndent").as_str() {
            "spaces-4" => "    ",
            "tab" => "\t",
            _ => "  ",
        };
        self.inline_code_rendering = self.bool("inlineCodeRenderingEnabled");
        self.copy_markdown = self.string("defaultCopyFormat") == "markdown";
        self.default_code_language = self.string("defaultCodeBlockLanguage");
    }

    pub fn disabled_lint_rules(&self) -> Vec<u16> {
        let mask = self.markdown_lint_disabled_mask;
        crate::text_document::markdown_lint::RULES
            .iter()
            .copied()
            .filter(|rule| (mask & (1_u64 << *rule)) != 0)
            .collect()
    }

    pub fn disable_lint_rule(cx: &mut App, rule: u16) {
        let mut rules = cx.global::<Settings>().disabled_lint_rules();
        if !rules.contains(&rule) {
            rules.push(rule);
            rules.sort_unstable();
            let codes: Vec<Value> = rules.into_iter().map(|r| json!(format!("MD{r:03}"))).collect();
            Self::set(cx, "markdownLintDisabledRules", Value::Array(codes));
        }
    }

    pub fn enable_lint_rule(cx: &mut App, rule: u16) {
        let mut rules = cx.global::<Settings>().disabled_lint_rules();
        let before = rules.len();
        rules.retain(|&r| r != rule);
        if rules.len() != before {
            let codes: Vec<Value> = rules.into_iter().map(|r| json!(format!("MD{r:03}"))).collect();
            Self::set(cx, "markdownLintDisabledRules", Value::Array(codes));
        }
    }
}

/// 沿用既有桌面版的数据目录，保留配置中尚未使用的字段。
pub fn config_path() -> Option<PathBuf> {
    if let Some(directory) = std::env::var_os("NOMO_DATA_DIR") { return Some(PathBuf::from(directory).join("config.json")); }
    #[cfg(target_os = "windows")]
    let directory = PathBuf::from(std::env::var_os("APPDATA")?);
    #[cfg(target_os = "macos")]
    let directory = PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support");
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let directory = PathBuf::from(std::env::var_os("HOME")?).join(".local/share");
    Some(directory.join("com.nomo.desktop/config.json"))
}

/// 本地快照目录：保存前的旧版本按文件名存放于此。
pub fn snapshot_dir() -> Option<PathBuf> {
    config_path().and_then(|path| path.parent().map(|dir| dir.join("gpui-snapshots")))
}

fn read_config() -> Option<Value> {
    let text = std::fs::read_to_string(config_path()?).ok()?;
    serde_json::from_str(&text).ok()
}

pub(crate) fn config_lock_file(root: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(root)?;
    std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .open(root.join("gpui-config.lock"))
}

fn write_setting(key: &str, value: &Value, zoom_control_visible: bool) -> std::io::Result<()> {
    let path = config_path().ok_or_else(|| std::io::Error::other("无法确定配置目录"))?;
    write_setting_at(path, key, value, zoom_control_visible)
}

fn write_setting_at(path: PathBuf, key: &str, value: &Value, zoom_control_visible: bool) -> std::io::Result<()> {
    let lock = config_lock_file(path.parent().ok_or_else(|| std::io::Error::other("配置目录无效"))?)?;
    lock.lock()?;
    let mut config = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<Value>(&text).map_err(|error| std::io::Error::other(format!("配置文件格式错误，未写入：{error}")))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(error) => return Err(error),
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs());
    let record = |key, value: &Value| json!({ "key": key, "value_json": value.to_string(), "updated_at": now });
    let root = config.as_object_mut().ok_or_else(|| std::io::Error::other("配置根节点不是对象"))?;
    let app = root.entry("app").or_insert_with(|| json!({ "settings": {} }));
    let settings = app
        .as_object_mut()
        .and_then(|app| Some(app.entry("settings").or_insert_with(|| json!({}))))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| std::io::Error::other("配置 app.settings 不是对象"))?;
    if key == "writingStatsVisible" {
        // 旧配置共用统计开关。第一次改统计时同时保存此前的缩放显隐，避免重启后重新绑定。
        settings.entry("zoomControlVisible").or_insert_with(|| record("zoomControlVisible", &json!(zoom_control_visible)));
    }
    settings.insert(key.to_string(), record(key, value));
    let bytes = serde_json::to_vec_pretty(&config).map_err(std::io::Error::other)?;
    crate::file_system::write_file_atomically(&path, &bytes).map_err(std::io::Error::other)
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[test]
    fn home_view_defaults_to_list_and_reuses_the_latest_valid_choice() {
        assert_eq!(Settings::default().string(HOME_VIEW), "list");
        assert_eq!(Settings::default().number(HOME_FOLDER_ROWS), 1.0);
        let record = |name: &str, time: u64| json!({"value_json": json!(name).to_string(), "updated_at": time});
        let mut config = json!({"app": {"settings": {
            "homeRecentView": record("list", 7),
            "homeFoldersView": record("cards", 7),
            "homeArchiveView": record("unknown", 10)
        }}});
        let view = |config: &Value| Settings::from_config(Some(config.clone())).string(HOME_VIEW);
        assert_eq!(view(&config), "list");
        config["app"]["settings"]["homeSearchView"] = record("cards", 8);
        assert_eq!(view(&config), "cards");
        config["app"]["settings"]["homeFavoritesView"] = record("list", 9);
        assert_eq!(view(&config), "list");
        config["app"]["settings"][HOME_VIEW] = record("cards", 1);
        assert_eq!(view(&config), "cards");
    }

    #[test]
    fn reviews_default_off_and_persist_changes() {
        assert!(!Settings::default().reviews_enabled);
        assert_eq!(default_value("reviewsEnabled"), json!(false));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let load = || Settings::from_config(Some(serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()));
        write_setting_at(path.clone(), "documentLineNumbersVisible", &json!(true), true).unwrap();
        assert!(!load().reviews_enabled);
        for enabled in [true, false] {
            write_setting_at(path.clone(), "reviewsEnabled", &json!(enabled), true).unwrap();
            let settings = load();
            assert_eq!(settings.reviews_enabled, enabled);
            assert!(settings.document_line_numbers);
        }
    }

    #[test]
    fn document_line_numbers_are_opt_in_and_independent_of_code() {
        let mut settings = Settings::default();
        assert!(!settings.document_line_numbers);
        settings.derive();
        assert!(!settings.document_line_numbers && settings.code_line_numbers);
        settings.values.insert("documentLineNumbersVisible".into(), json!(true));
        settings.values.insert("codeBlockLineNumbersVisible".into(), json!(false));
        settings.derive();
        assert!(settings.document_line_numbers && !settings.code_line_numbers);
        settings.values.remove("documentLineNumbersVisible");
        settings.derive();
        assert!(!settings.document_line_numbers && !settings.code_line_numbers);
    }

    #[test]
    fn file_tree_sort_persists_and_falls_back_to_name() {
        assert_eq!(Settings::default().file_tree_sort, FileTreeSort::Name);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let load = || Settings::from_config(Some(serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()));
        for sort in [FileTreeSort::ModifiedAscending, FileTreeSort::ModifiedDescending, FileTreeSort::Name] {
            write_setting_at(path.clone(), "fileTreeSort", &json!(sort.setting_value()), true).unwrap();
            assert_eq!(load().file_tree_sort, sort);
        }
        write_setting_at(path.clone(), "fileTreeSort", &json!("unknown"), true).unwrap();
        assert_eq!(load().file_tree_sort, FileTreeSort::Name);
    }

    #[test]
    fn gitignore_preference_is_opt_in_for_new_and_existing_configs() {
        assert!(!Settings::default().bool("respectGitIgnore"));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let load = || Settings::from_config(Some(serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()));
        write_setting_at(path.clone(), "filePreviewEnabled", &json!(false), true).unwrap();
        assert!(!load().bool("respectGitIgnore"));
        for enabled in [true, false] {
            write_setting_at(path.clone(), "respectGitIgnore", &json!(enabled), true).unwrap();
            let settings = load();
            assert_eq!(settings.bool("respectGitIgnore"), enabled);
            assert!(!settings.bool("filePreviewEnabled"));
        }
    }

    #[test]
    fn startup_layout_defaults_on_and_respects_opt_out() {
        let mut settings = Settings::default();
        assert!(settings.bool("restoreSessionOnStartup"));
        settings.values.insert("restoreSessionOnStartup".into(), json!(false));
        assert!(!settings.bool("restoreSessionOnStartup"));
    }

    #[test]
    fn interface_layout_prompt_is_independent_of_existing_preferences() {
        let new = Settings::from_config(None);
        assert!(!new.bool(INTERFACE_LAYOUT_PROMPT_SHOWN));
        assert!(!new.values.contains_key("compactMode"));
        for existing in [None, Some(false), Some(true)] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.json");
            let load = || Settings::from_config(Some(serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()));
            write_setting_at(path.clone(), "fontSize", &json!(18), true).unwrap();
            if let Some(compact) = existing {
                write_setting_at(path.clone(), "compactMode", &json!(compact), true).unwrap();
            }
            assert!(!load().bool(INTERFACE_LAYOUT_PROMPT_SHOWN));
            write_setting_at(path.clone(), INTERFACE_LAYOUT_PROMPT_SHOWN, &json!(true), true).unwrap();
            let shown = load();
            assert!(shown.bool(INTERFACE_LAYOUT_PROMPT_SHOWN));
            assert_eq!(shown.values.get("compactMode").and_then(Value::as_bool), existing);
            assert_eq!(shown.number("fontSize"), 18.);
            write_setting_at(path.clone(), "compactMode", &json!(!shown.compact_mode), true).unwrap();
            assert!(load().bool(INTERFACE_LAYOUT_PROMPT_SHOWN));
        }
    }

    #[test]
    fn interface_layout_saves_both_choices_in_the_existing_setting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        for compact in [false, true, false] {
            write_setting_at(path.clone(), "compactMode", &json!(compact), true).unwrap();
            let config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(config["app"]["settings"]["compactMode"]["value_json"], compact.to_string());
            assert_eq!(Settings::from_config(Some(config)).compact_mode, compact);
        }
    }

    #[test]
    fn startup_segments_preserve_boolean_preferences() {
        use crate::ui::settings_schema::{CATEGORIES, Control, Page};

        let Page::Groups(groups) = CATEGORIES[0].page else { panic!("expected general settings") };
        assert_eq!(CATEGORIES[0].title, "settings.category.general");
        assert_eq!(groups[1].title, "settings.group.basics");
        let item = &groups[1].items[0];
        assert_eq!(item.key, "restoreSessionOnStartup");
        let Control::BoolSegments(options) = item.control else { panic!("expected two startup buttons") };
        assert_eq!(options, &[
            (false, "settings.restoreSessionOnStartup.choice.home"),
            (true, "settings.restoreSessionOnStartup.choice.restore"),
        ]);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        for &(restore, _) in options {
            write_setting_at(path.clone(), item.key, &Value::from(restore), true).unwrap();
            let config = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let settings = Settings::from_config(Some(config));
            assert_eq!(settings.value(item.key), Value::Bool(restore));
            assert_eq!(settings.bool(item.key), restore);
        }
    }
}

#[cfg(test)]
mod clipboard_tests {
    use super::*;

    #[test]
    fn clipboard_default_copy_setting_updates_and_falls_back_to_readable() {
        let mut settings = Settings::default();
        assert_eq!(settings.string("defaultCopyFormat"), "readable");
        assert!(!settings.copy_markdown);
        for (value, expected) in [(json!("markdown"), true), (json!("readable"), false), (json!("unknown"), false), (Value::Null, false)] {
            settings.values.insert("defaultCopyFormat".into(), value);
            settings.derive();
            assert_eq!(settings.copy_markdown, expected);
        }
    }
}
