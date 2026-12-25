//! 跨平台原生拼写检查与个人词典。
//!
//! - Windows 使用系统原生 `ISpellCheckerFactory` / `ISpellChecker`（零内置词典体积）。
//! - macOS 使用 AppKit `NSSpellChecker`。
//! - Linux 按需探测系统 Hunspell / MySpell / `/usr/share/dict` 词典。
//! 仅对可见窗口内抽取的非代码正文词元做有界缓存检查，不缓存全文。

use crate::nomo_mark::parse::ParsedWindow;
use pulldown_cmark::{Event, Tag, TagEnd};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use unicode_segmentation::UnicodeSegmentation;

const MAX_USER_WORDS: usize = 20_000;
const MAX_CACHE_ENTRIES: usize = 4_096;
const MAX_WINDOW_WORDS: usize = 2_048;

static DICT_VERSION: AtomicU64 = AtomicU64::new(1);

pub(crate) fn dictionary_version() -> u64 {
    DICT_VERSION.load(Ordering::Acquire)
}

fn bump_dictionary_version() {
    DICT_VERSION.fetch_add(1, Ordering::AcqRel);
}

#[derive(Default)]
struct DictionaryStore {
    loaded: bool,
    /// 保留用户添加时的原始拼写用于设置页展示，匹配时按小写比较。
    words: BTreeSet<String>,
    lower: HashSet<String>,
    session_ignored: HashSet<String>,
}

fn store() -> &'static Mutex<DictionaryStore> {
    static STORE: OnceLock<Mutex<DictionaryStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(DictionaryStore::default()))
}

fn dictionary_path() -> Option<PathBuf> {
    crate::settings::config_path()
        .and_then(|path| path.parent().map(|dir| dir.join("user-dictionary.txt")))
}

fn ensure_loaded(state: &mut DictionaryStore) {
    if state.loaded {
        return;
    }
    state.loaded = true;
    let Some(path) = dictionary_path() else {
        return;
    };
    let Ok(content) = std::fs::read_to_string(path) else {
        return;
    };
    for line in content.lines() {
        let word = line.trim();
        if word.is_empty() || word.len() > 64 || state.words.len() >= MAX_USER_WORDS {
            continue;
        }
        let folded = word.to_lowercase();
        if state.lower.insert(folded) {
            state.words.insert(word.to_owned());
        }
    }
}

fn persist_dictionary(words: &BTreeSet<String>) {
    let Some(path) = dictionary_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut content = String::new();
    for word in words {
        content.push_str(word);
        content.push('\n');
    }
    let temp = path.with_extension("txt.tmp");
    if std::fs::write(&temp, content.as_bytes()).is_ok() {
        let _ = std::fs::rename(&temp, &path).or_else(|_| std::fs::write(&path, content.as_bytes()));
    }
}

pub(crate) fn user_words() -> Vec<String> {
    let mut state = store().lock().unwrap_or_else(|e| e.into_inner());
    ensure_loaded(&mut state);
    state.words.iter().cloned().collect()
}

pub(crate) fn is_user_known(word: &str) -> bool {
    let folded = word.to_lowercase();
    let mut state = store().lock().unwrap_or_else(|e| e.into_inner());
    ensure_loaded(&mut state);
    state.lower.contains(&folded) || state.session_ignored.contains(&folded)
}

pub(crate) fn add_user_word(word: &str) {
    let trimmed = word.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return;
    }
    let folded = trimmed.to_lowercase();
    let snapshot = {
        let mut state = store().lock().unwrap_or_else(|e| e.into_inner());
        ensure_loaded(&mut state);
        if state.words.len() >= MAX_USER_WORDS || !state.lower.insert(folded) {
            return;
        }
        state.words.insert(trimmed.to_owned());
        state.words.clone()
    };
    persist_dictionary(&snapshot);
    bump_dictionary_version();
}

pub(crate) fn remove_user_word(word: &str) {
    let folded = word.trim().to_lowercase();
    let snapshot = {
        let mut state = store().lock().unwrap_or_else(|e| e.into_inner());
        ensure_loaded(&mut state);
        if !state.lower.remove(&folded) {
            return;
        }
        state.words.retain(|entry| entry.to_lowercase() != folded);
        state.words.clone()
    };
    persist_dictionary(&snapshot);
    bump_dictionary_version();
}

pub(crate) fn ignore_for_session(word: &str) {
    let folded = word.trim().to_lowercase();
    if folded.is_empty() {
        return;
    }
    {
        let mut state = store().lock().unwrap_or_else(|e| e.into_inner());
        ensure_loaded(&mut state);
        if !state.session_ignored.insert(folded) {
            return;
        }
    }
    bump_dictionary_version();
}

fn word_cache() -> &'static Mutex<HashMap<(String, String), bool>> {
    static CACHE: OnceLock<Mutex<HashMap<(String, String), bool>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_checkable_script(ch: char) -> bool {
    matches!(
        ch,
        'A'..='Z'
            | 'a'..='z'
            | '\u{00C0}'..='\u{024F}'
            | '\u{0370}'..='\u{03FF}'
            | '\u{0400}'..='\u{04FF}'
    )
}

fn is_camel_case(word: &str) -> bool {
    let mut seen_lower = false;
    let mut seen_upper_after_lower = false;
    for (idx, ch) in word.chars().enumerate() {
        if ch.is_lowercase() {
            seen_lower = true;
        } else if ch.is_uppercase() && idx > 0 && seen_lower {
            seen_upper_after_lower = true;
            break;
        }
    }
    seen_upper_after_lower
}

fn should_check_word(word: &str, ignore_camel_case: bool, ignore_uppercase: bool) -> bool {
    let char_count = word.chars().count();
    if !(2..=48).contains(&char_count) {
        return false;
    }
    if word.chars().any(|c| c.is_ascii_digit() || matches!(c, '_' | '@' | '/' | '\\')) {
        return false;
    }
    // 至少包含两个拉丁/希腊/西里尔字母，且不含 CJK 字符（避免中英混排误伤）。
    let mut alpha_count = 0usize;
    for ch in word.chars() {
        if is_checkable_script(ch) {
            alpha_count += 1;
        } else if ch == '\'' || ch == '\u{2019}' || ch == '-' {
            continue;
        } else {
            return false;
        }
    }
    if alpha_count < 2 {
        return false;
    }
    if ignore_uppercase && word.chars().filter(|c| c.is_alphabetic()).all(|c| c.is_uppercase()) {
        return false;
    }
    if ignore_camel_case && is_camel_case(word) {
        return false;
    }
    true
}

/// 从已解析的可见窗口中提取需要拼写检查的正文词元（跳过代码、公式、链接目标、HTML 与 Front Matter）。
pub(crate) fn extract_words(
    parsed: &ParsedWindow,
    ignore_camel_case: bool,
    ignore_uppercase: bool,
) -> Vec<(Range<usize>, String)> {
    let source = &parsed.source;
    let fm_end = if parsed.identity.from_byte == 0 {
        crate::nomo_mark::nomo_syntax::front_matter_end(source).unwrap_or(0)
    } else {
        0
    };
    let mut words = Vec::new();
    let mut code_depth = 0usize;
    let mut image_depth = 0usize;
    let mut link_depth = 0usize;
    for (event, range) in &parsed.events {
        match event {
            Event::Start(Tag::CodeBlock(_)) => code_depth += 1,
            Event::End(TagEnd::CodeBlock) => code_depth = code_depth.saturating_sub(1),
            Event::Start(Tag::Image { .. }) => image_depth += 1,
            Event::End(TagEnd::Image) => image_depth = image_depth.saturating_sub(1),
            Event::Start(Tag::Link { .. }) => link_depth += 1,
            Event::End(TagEnd::Link) => link_depth = link_depth.saturating_sub(1),
            Event::Text(_) if code_depth == 0 && image_depth == 0 => {
                if range.end <= fm_end || range.start >= source.len() {
                    continue;
                }
                let start = range.start.max(fm_end);
                let end = range.end.min(source.len());
                if !source.is_char_boundary(start) || !source.is_char_boundary(end) {
                    continue;
                }
                let slice = &source[start..end];
                // 跳过形如 URL/路径/邮箱的整段文本。
                if link_depth > 0
                    && (slice.contains("://") || slice.starts_with("www.") || slice.contains('@'))
                {
                    continue;
                }
                for (offset, token) in slice.unicode_word_indices() {
                    let trimmed = token.trim_matches(|c| matches!(c, '\'' | '\u{2019}' | '-'));
                    if trimmed.is_empty() {
                        continue;
                    }
                    let trim_lead = token.find(trimmed).unwrap_or(0);
                    let word_start = start + offset + trim_lead;
                    let word_end = word_start + trimmed.len();
                    // 跳过 URL、路径或标识符片段中的词（紧邻 ://、/、_、@、.扩展名）。
                    let prev_byte = word_start.checked_sub(1).and_then(|i| source.as_bytes().get(i)).copied();
                    let next_byte = source.as_bytes().get(word_end).copied();
                    if matches!(prev_byte, Some(b'/' | b'\\' | b'@' | b'_'))
                        || matches!(next_byte, Some(b'/' | b'\\' | b'@' | b'_'))
                    {
                        continue;
                    }
                    if next_byte == Some(b':') && source[word_end..].starts_with("://") {
                        continue;
                    }
                    if !should_check_word(trimmed, ignore_camel_case, ignore_uppercase) {
                        continue;
                    }
                    if is_user_known(trimmed) {
                        continue;
                    }
                    words.push((word_start..word_end, trimmed.to_owned()));
                    if words.len() >= MAX_WINDOW_WORDS {
                        return words;
                    }
                }
            }
            _ => {}
        }
    }
    words
}

/// 批量检查一组词元，返回拼写错误的词集合（结合有界内存缓存与系统原生引擎）。
pub(crate) fn check_words(words: &[String], language: &str) -> HashSet<String> {
    let mut misspelled = HashSet::new();
    if words.is_empty() {
        return misspelled;
    }
    let lang = resolved_language(language);
    let mut uncached = Vec::new();
    {
        let cache = word_cache().lock().unwrap_or_else(|e| e.into_inner());
        for word in words {
            if is_user_known(word) {
                continue;
            }
            let key = (lang.clone(), word.clone());
            if let Some(&bad) = cache.get(&key) {
                if bad {
                    misspelled.insert(word.clone());
                }
            } else {
                uncached.push(word.clone());
            }
        }
    }
    if uncached.is_empty() {
        return misspelled;
    }
    let checked = platform::check_batch(&uncached, &lang);
    {
        let mut cache = word_cache().lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() + checked.len() > MAX_CACHE_ENTRIES {
            cache.clear();
        }
        for (word, bad) in checked {
            if bad {
                misspelled.insert(word.clone());
            }
            cache.insert((lang.clone(), word), bad);
        }
    }
    misspelled
}

/// 获取最多 `limit` 个候选替换词。
pub(crate) fn suggest(word: &str, language: &str, limit: usize) -> Vec<String> {
    if word.trim().is_empty() || limit == 0 {
        return Vec::new();
    }
    let lang = resolved_language(language);
    platform::suggest(word, &lang, limit)
}

fn resolved_language(setting: &str) -> String {
    let trimmed = setting.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        platform::default_language()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(windows)]
mod platform {
    use windows::Win32::Globalization::{
        CORRECTIVE_ACTION_NONE, ISpellChecker, ISpellCheckerFactory, ISpellingError,
        SpellCheckerFactory,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows::core::{PCWSTR, PWSTR};

    struct ComGuard(bool);
    impl ComGuard {
        fn init() -> Self {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            Self(hr.is_ok())
        }
    }
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    fn to_wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn create_checker(language: &str) -> Option<ISpellChecker> {
        let factory: ISpellCheckerFactory =
            unsafe { CoCreateInstance(&SpellCheckerFactory, None, CLSCTX_INPROC_SERVER) }.ok()?;
        let candidates = [language, "en-US", "en-GB"];
        for tag in candidates {
            if tag.is_empty() {
                continue;
            }
            let wide = to_wide(tag);
            let supported = unsafe { factory.IsSupported(PCWSTR(wide.as_ptr())) }
                .ok()
                .is_some_and(|b| b.as_bool());
            if supported {
                if let Ok(checker) = unsafe { factory.CreateSpellChecker(PCWSTR(wide.as_ptr())) } {
                    return Some(checker);
                }
            }
        }
        // 回退至系统首个可用语言。
        if let Ok(langs) = unsafe { factory.SupportedLanguages() } {
            let mut ptrs = [PWSTR::null(); 1];
            let mut fetched = 0u32;
            let _ = unsafe { langs.Next(&mut ptrs, Some(&mut fetched)) };
            if fetched > 0 && !ptrs[0].is_null() {
                let tag = unsafe { ptrs[0].to_string() }.ok();
                unsafe { CoTaskMemFree(Some(ptrs[0].0 as *const _)) };
                if let Some(tag) = tag {
                    let wide = to_wide(&tag);
                    if let Ok(checker) = unsafe { factory.CreateSpellChecker(PCWSTR(wide.as_ptr())) }
                    {
                        return Some(checker);
                    }
                }
            }
        }
        None
    }

    pub(super) fn default_language() -> String {
        if let Some(locale) = sys_locale::get_locale() {
            let normalized = locale.replace('_', "-");
            if normalized.starts_with("en-")
                || normalized.starts_with("de-")
                || normalized.starts_with("fr-")
                || normalized.starts_with("es-")
                || normalized.starts_with("ru-")
            {
                return normalized;
            }
        }
        "en-US".to_owned()
    }

    pub(super) fn check_batch(words: &[String], language: &str) -> Vec<(String, bool)> {
        let _com = ComGuard::init();
        let Some(checker) = create_checker(language) else {
            return words.iter().map(|w| (w.clone(), false)).collect();
        };
        let mut results = Vec::with_capacity(words.len());
        for word in words {
            let wide = to_wide(word);
            let mut misspelled = false;
            if let Ok(errors) = unsafe { checker.Check(PCWSTR(wide.as_ptr())) } {
                let mut item: Option<ISpellingError> = None;
                let hr = unsafe { errors.Next(&mut item) };
                if hr.is_ok()
                    && let Some(err) = item
                    && let Ok(action) = unsafe { err.CorrectiveAction() }
                    && action != CORRECTIVE_ACTION_NONE
                {
                    misspelled = true;
                }
            }
            results.push((word.clone(), misspelled));
        }
        results
    }

    pub(super) fn suggest(word: &str, language: &str, limit: usize) -> Vec<String> {
        let _com = ComGuard::init();
        let Some(checker) = create_checker(language) else {
            return Vec::new();
        };
        let wide = to_wide(word);
        let Ok(suggestions) = (unsafe { checker.Suggest(PCWSTR(wide.as_ptr())) }) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut buf = vec![PWSTR::null(); limit.min(8)];
        let mut fetched = 0u32;
        let _ = unsafe { suggestions.Next(&mut buf, Some(&mut fetched)) };
        for ptr in buf.into_iter().take(fetched as usize) {
            if !ptr.is_null() {
                if let Ok(text) = unsafe { ptr.to_string() } {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
                        out.push(trimmed.to_owned());
                    }
                }
                unsafe { CoTaskMemFree(Some(ptr.0 as *const _)) };
            }
        }
        out.truncate(limit);
        out
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2_app_kit::NSSpellChecker;
    use objc2_foundation::{NSNotFound, NSRange, NSString};

    pub(super) fn default_language() -> String {
        "en_US".to_owned()
    }

    pub(super) fn check_batch(words: &[String], language: &str) -> Vec<(String, bool)> {
        let checker = unsafe { NSSpellChecker::sharedSpellChecker() };
        let lang = NSString::from_str(&language.replace('-', "_"));
        let mut results = Vec::with_capacity(words.len());
        for word in words {
            let text = NSString::from_str(word);
            let range = unsafe {
                checker.checkSpellingOfString_startingAt_language_wrap_inSpellDocumentWithTag_wordCount(
                    &text,
                    0,
                    Some(&lang),
                    false,
                    0,
                    std::ptr::null_mut(),
                )
            };
            let bad = range.location != NSNotFound as usize && range.length > 0;
            results.push((word.clone(), bad));
        }
        results
    }

    pub(super) fn suggest(word: &str, language: &str, limit: usize) -> Vec<String> {
        let checker = unsafe { NSSpellChecker::sharedSpellChecker() };
        let text = NSString::from_str(word);
        let lang = NSString::from_str(&language.replace('-', "_"));
        let range = NSRange::new(0, text.length());
        let Some(guesses) = (unsafe {
            checker.guessesForWordRange_inString_language_inSpellDocumentWithTag(
                range,
                &text,
                Some(&lang),
                0,
            )
        }) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for guess in guesses.iter().take(limit) {
            let s = guess.to_string();
            if !s.is_empty() && !out.contains(&s) {
                out.push(s);
            }
        }
        out
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};

    const MAX_DICT_WORDS: usize = 200_000;

    struct LinuxDict {
        language: String,
        words: HashSet<String>,
    }

    fn cache() -> &'static Mutex<Option<LinuxDict>> {
        static CACHE: OnceLock<Mutex<Option<LinuxDict>>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(None))
    }

    pub(super) fn default_language() -> String {
        "en_US".to_owned()
    }

    fn candidate_paths(language: &str) -> Vec<PathBuf> {
        let tag = language.replace('-', "_");
        let dirs = [
            "/usr/share/hunspell",
            "/usr/share/myspell/dicts",
            "/usr/share/myspell",
            "/usr/local/share/hunspell",
        ];
        let mut paths = Vec::new();
        for dir in dirs {
            paths.push(PathBuf::from(dir).join(format!("{tag}.dic")));
            paths.push(PathBuf::from(dir).join("en_US.dic"));
            paths.push(PathBuf::from(dir).join("en_GB.dic"));
        }
        paths.push(PathBuf::from("/usr/share/dict/words"));
        paths
    }

    fn load_dict(language: &str) -> HashSet<String> {
        for path in candidate_paths(language) {
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            let is_hunspell = path.extension().and_then(|e| e.to_str()) == Some("dic");
            let mut set = HashSet::new();
            for (idx, line) in content.lines().enumerate() {
                if is_hunspell && idx == 0 && line.trim().chars().all(|c| c.is_ascii_digit()) {
                    continue;
                }
                let stem = line.split('/').next().unwrap_or("").trim();
                if stem.is_empty() {
                    continue;
                }
                set.insert(stem.to_lowercase());
                if set.len() >= MAX_DICT_WORDS {
                    break;
                }
            }
            if !set.is_empty() {
                return set;
            }
        }
        HashSet::new()
    }

    fn known(dict: &HashSet<String>, word: &str) -> bool {
        let lower = word.to_lowercase();
        if dict.contains(&lower) {
            return true;
        }
        for suffix in ["s", "es", "ed", "ing", "er", "est", "ly", "d"] {
            if let Some(stem) = lower.strip_suffix(suffix)
                && stem.len() >= 2
                && (dict.contains(stem) || dict.contains(&format!("{stem}e")))
            {
                return true;
            }
        }
        if let Some(stem) = lower.strip_suffix("ies")
            && dict.contains(&format!("{stem}y"))
        {
            return true;
        }
        false
    }

    pub(super) fn check_batch(words: &[String], language: &str) -> Vec<(String, bool)> {
        let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        let reload = guard
            .as_ref()
            .is_none_or(|dict| dict.language != language);
        if reload {
            *guard = Some(LinuxDict {
                language: language.to_owned(),
                words: load_dict(language),
            });
        }
        let dict = &guard.as_ref().unwrap().words;
        if dict.is_empty() {
            return words.iter().map(|w| (w.clone(), false)).collect();
        }
        words.iter().map(|w| (w.clone(), !known(dict, w))).collect()
    }

    pub(super) fn suggest(word: &str, language: &str, limit: usize) -> Vec<String> {
        let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        let Some(dict) = guard.as_ref().filter(|d| d.language == language && !d.words.is_empty())
        else {
            return Vec::new();
        };
        let lower = word.to_lowercase();
        let chars: Vec<char> = lower.chars().collect();
        let mut out = Vec::new();
        let try_push = |out: &mut Vec<String>, cand: String| {
            if out.len() < limit && dict.words.contains(&cand) && !out.contains(&cand) {
                out.push(cand);
            }
        };
        // 1-edit deletions & transpositions
        for i in 0..chars.len() {
            let mut s = String::with_capacity(lower.len());
            for (j, &c) in chars.iter().enumerate() {
                if j != i {
                    s.push(c);
                }
            }
            try_push(&mut out, s);
            if i + 1 < chars.len() {
                let mut t = chars.clone();
                t.swap(i, i + 1);
                try_push(&mut out, t.into_iter().collect());
            }
            if out.len() >= limit {
                return out;
            }
        }
        // 1-edit ASCII substitutions
        for i in 0..chars.len() {
            for c in 'a'..='z' {
                if c == chars[i] {
                    continue;
                }
                let mut t = chars.clone();
                t[i] = c;
                try_push(&mut out, t.into_iter().collect());
                if out.len() >= limit {
                    return out;
                }
            }
        }
        out.truncate(limit);
        out
    }
}
