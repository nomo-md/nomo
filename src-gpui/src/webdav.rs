//! Remote resources use a stable connection-scoped path in session and library records.
//! Logical paths remain stable while the user moves the physical offline folder.
pub(crate) mod offline;
mod sync;
use crate::ui::toolbar_i18n::UiMessage;
use percent_encoding::percent_decode_str;
use reqwest::{
    Method, StatusCode, Url,
    blocking::{Client, RequestBuilder, Response},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs::File,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{OnceLock, RwLock},
    time::Duration,
};

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Config {
    pub name: String,
    pub provider: Provider,
    pub address: String,
    pub root: String,
    pub username: String,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Provider {
    Jianguoyun,
    Nextcloud,
    Synology,
    #[default]
    #[serde(other)]
    Custom,
}

impl Provider {
    pub(crate) fn from_address(address: &str) -> Self {
        let Ok(url) = Url::parse(address.trim()) else { return Self::Custom; };
        if !matches!(url.scheme(), "http" | "https") { return Self::Custom; }
        if url.host_str().is_some_and(|host| host == "jianguoyun.com" || host.ends_with(".jianguoyun.com")) {
            Self::Jianguoyun
        } else if url.path().contains("/remote.php/dav/") || url.path().ends_with("/remote.php/dav") {
            Self::Nextcloud
        } else if matches!(url.port(), Some(5005 | 5006)) {
            Self::Synology
        } else {
            Self::Custom
        }
    }
}

// Index the immutable virtual roots once when settings change. The display name
// is intentionally excluded from both the document paths and the keyring key.
static ACTIVE: RwLock<Vec<(PathBuf, Config)>> = RwLock::new(Vec::new());
const LIST_LIMIT: u64 = 4 * 1024 * 1024;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

pub(crate) fn certificate_error(error: &reqwest::Error) -> Option<UiMessage> {
    let mut cause = error.source();
    while let Some(current) = cause {
        if let Some(rustls::Error::InvalidCertificate(reason)) = current.downcast_ref() {
            return Some(UiMessage::new(match reason {
                rustls::CertificateError::UnknownIssuer => "dav.untrustedCertificate",
                _ => "dav.invalidCertificate",
            }));
        }
        // The TLS connector wraps the handshake error in io::Error, whose source()
        // can skip the inner error itself. Inspect that value before following its source.
        cause = match current.downcast_ref::<io::Error>().and_then(io::Error::get_ref) {
            Some(inner) => Some(inner),
            None => current.source(),
        };
    }
    None
}

fn namespace() -> Option<&'static Path> {
    static NAMESPACE: OnceLock<Option<PathBuf>> = OnceLock::new();
    NAMESPACE
        .get_or_init(|| {
            let config = crate::settings::config_path()?;
            Some(
                std::path::absolute(config.parent()?)
                    .ok()?
                    .join("webdav-workspaces"),
            )
        })
        .as_deref()
}

pub(crate) fn is_remote(path: &Path) -> bool {
    namespace().is_some_and(|base| path.starts_with(base))
}

/// Filesystem canonicalization applies only to local document identities.
pub(crate) fn document_path(path: &Path) -> PathBuf {
    if is_remote(path) {
        return path.to_owned();
    }
    let canonical = path.canonicalize().or_else(|e|path.parent().zip(path.file_name()).ok_or(e).and_then(|(parent,name)|Ok(parent.canonicalize()?.join(name)))).unwrap_or_else(|_| path.to_owned());
    offline::logical_path(&canonical).unwrap_or(canonical)
}

pub(crate) fn is_root(path: &Path) -> bool {
    namespace()
        .and_then(|base| path.strip_prefix(base).ok())
        .is_some_and(|suffix| suffix.components().count() == 2)
}

pub(crate) fn workspaces() -> Vec<(PathBuf, Config)> {
    ACTIVE.read().expect("WebDAV configuration lock").clone()
}

pub(crate) fn saved(value: serde_json::Value) -> Vec<Config> {
    let entries = match value {
        serde_json::Value::Array(entries) => entries,
        legacy => vec![legacy],
    };
    entries.into_iter().filter_map(|entry| {
        let infer_provider = entry.get("provider").is_none();
        let mut config: Config = serde_json::from_value(entry).ok()?;
        if infer_provider { config.provider = Provider::from_address(&config.address); }
        let root = config.workspace().ok()?;
        if config.name.trim().is_empty() {
            config.name = root.file_name()?.to_string_lossy().into_owned();
        }
        Some(config)
    }).collect()
}

pub(crate) fn activate(configs: Vec<Config>) {
    *ACTIVE.write().expect("WebDAV configuration lock") = configs.into_iter()
        .filter_map(|config| Some((config.workspace().ok()?, config))).collect();
    offline::resume();
}

fn connection(path: &Path) -> Option<(PathBuf, Config)> {
    ACTIVE.read().expect("WebDAV configuration lock").iter()
        .find(|(root, _)| path.starts_with(root)).cloned()
}

pub(crate) fn workspace_for(path:&Path)->Option<PathBuf>{connection(path).map(|(root,_)|root)}

pub(crate) fn root_name(path: &Path) -> Option<String> {
    if !is_root(path) { return None; }
    connection(path).map(|(_, config)| config.name)
}

pub(crate) fn valid_segment(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\', '\0'])
        && !name.chars().any(char::is_control)
        && matches!(
            Path::new(name).components().collect::<Vec<_>>().as_slice(),
            [Component::Normal(_)]
        )
}

impl Config {
    fn collection(&self) -> io::Result<Url> {
        let mut url = Url::parse(self.address.trim()).map_err(|_| invalid("WebDAV 地址无效"))?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid(
                "请填写 HTTP(S) WebDAV 地址，并在单独的字段中填写账号密码",
            ));
        }
        {
            let mut parts = url
                .path_segments_mut()
                .map_err(|_| invalid("WebDAV 地址无效"))?;
            parts.pop_if_empty();
            for name in self.root.split('/').filter(|part| !part.is_empty()) {
                if !valid_segment(name) {
                    return Err(invalid("WebDAV 根路径包含无效目录名"));
                }
                parts.push(name);
            }
            parts.push("");
        }
        Ok(url)
    }

    pub(crate) fn key(&self) -> io::Result<String> {
        let namespace = namespace().ok_or_else(|| invalid("无法确定应用数据目录"))?;
        let mut hash = Sha256::new();
        for part in [
            namespace.to_string_lossy().as_ref(),
            self.collection()?.as_str(),
            self.username.as_str(),
        ] {
            hash.update(part.as_bytes());
            hash.update([0]);
        }
        Ok(format!("{:x}", hash.finalize()))
    }

    pub fn workspace(&self) -> io::Result<PathBuf> {
        let url = self.collection()?;
        let label = self
            .root
            .split('/')
            .rfind(|s| !s.is_empty())
            .or_else(|| url.host_str())
            .unwrap_or("WebDAV");
        let label = if valid_segment(label) {
            label
        } else {
            "WebDAV"
        };
        Ok(namespace()
            .ok_or_else(|| invalid("无法确定应用数据目录"))?
            .join(self.key()?)
            .join(label))
    }

    fn credential(&self) -> io::Result<keyring::Entry> {
        keyring::Entry::new("com.nomo.desktop.webdav", &self.key()?).map_err(io::Error::other)
    }

    pub fn stored_password(&self) -> io::Result<Option<String>> {
        if self.username.is_empty() {
            return Ok(None);
        }
        match self.credential()?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(io::Error::other(error)),
        }
    }

    pub fn password(&self) -> io::Result<String> {
        Ok(self.stored_password()?.unwrap_or_default())
    }

    pub fn store_password(&self, password: &str) -> io::Result<()> {
        if !self.username.is_empty() {
            self.credential()?
                .set_password(password)
                .map_err(io::Error::other)?;
        }
        Ok(())
    }

    pub fn forget_password(&self) -> io::Result<()> {
        if self.username.is_empty() {
            return Ok(());
        }
        match self.credential()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(io::Error::other(error)),
        }
    }

    pub fn test(&self, password: String) -> io::Result<()> {
        let dav = Dav::new(self.clone(), password)?;
        dav.list(&dav.root, true).map(|_| ())
    }
}

pub(crate) struct Dav {
    client: Client,
    config: Config,
    password: String,
    pub root: PathBuf,
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub name: String,
    pub directory: bool,
    pub etag: Option<String>,
    pub modified: Option<String>,
    pub length: Option<u64>,
    pub pending: bool,
}

impl Dav {
    fn new(config: Config, password: String) -> io::Result<Self> {
        crate::ensure_tls_provider();
        let root = config.workspace()?;
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(io::Error::other)?;
        Ok(Self {
            client,
            config,
            password,
            root,
        })
    }

    pub fn for_path(path: &Path) -> io::Result<Self> {
        let (_, config) = connection(path).ok_or_else(|| invalid("此文档所属的云端工作区未连接"))?;
        let password = config.password()?;
        Self::new(config, password)
    }

    fn url(&self, path: &Path, directory: bool) -> io::Result<Url> {
        let suffix = path
            .strip_prefix(&self.root)
            .map_err(|_| invalid("路径超出 WebDAV 根目录"))?;
        let mut url = self.config.collection()?;
        let mut parts = url
            .path_segments_mut()
            .map_err(|_| invalid("WebDAV 地址无效"))?;
        parts.pop_if_empty();
        for part in suffix.components() {
            let Component::Normal(name) = part else {
                return Err(invalid("路径超出 WebDAV 根目录"));
            };
            let name = name
                .to_str()
                .filter(|s| valid_segment(s))
                .ok_or_else(|| invalid("无效的 WebDAV 文件名"))?;
            parts.push(name);
        }
        if directory || path == self.root {
            parts.push("");
        }
        drop(parts);
        Ok(url)
    }

    fn request(&self, method: &'static [u8], url: Url) -> RequestBuilder {
        let request = self
            .client
            .request(Method::from_bytes(method).expect("DAV method"), url);
        if self.config.username.is_empty() {
            request
        } else {
            request.basic_auth(&self.config.username, Some(&self.password))
        }
    }

    fn response(request: RequestBuilder) -> io::Result<Response> {
        request.send().map_err(|error| {
            if error.is_timeout() {
                io::Error::new(io::ErrorKind::TimedOut, "WebDAV 请求超时")
            } else if error.is_connect() {
                match certificate_error(&error) {
                    Some(message) => io::Error::other(message),
                    None => io::Error::new(io::ErrorKind::NotConnected, "无法连接 WebDAV 服务器，请检查地址或网络"),
                }
            } else {
                io::Error::other(format!("WebDAV 请求失败：{}", error.without_url()))
            }
        })
    }

    fn send(request: RequestBuilder) -> io::Result<Response> {
        Self::check_response(Self::response(request)?)
    }

    fn check_response(response: Response) -> io::Result<Response> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let (kind, message) = match status.as_u16() {
            401 => (io::ErrorKind::PermissionDenied, "用户名或密码错误"),
            403 => (io::ErrorKind::PermissionDenied, "没有访问权限"),
            405 | 501 => (io::ErrorKind::Unsupported, "服务器不支持此操作"),
            404 => (io::ErrorKind::NotFound, "文件或目录不存在"),
            412 => (io::ErrorKind::AlreadyExists, "目标已存在"),
            423 => (io::ErrorKind::ResourceBusy, "文件已锁定"),
            408 | 429 | 500 | 502 | 503 | 504 => (io::ErrorKind::ResourceBusy, "服务器暂时无法处理请求"),
            507 => (io::ErrorKind::StorageFull, "服务器空间不足"),
            _ => (io::ErrorKind::Other, "服务器拒绝请求"),
        };
        Err(io::Error::new(kind, format!("WebDAV {status}：{message}")))
    }

    pub fn list(&self, path: &Path, children: bool) -> io::Result<Vec<Entry>> {
        let url = self.url(path, children)?;
        let response = Self::send(
            self.request(b"PROPFIND", url.clone())
                .header("Depth", if children { "1" } else { "0" })
                .header("Content-Type", "application/xml")
                .body(r#"<propfind xmlns="DAV:"><prop><resourcetype/><getetag/><getlastmodified/><getcontentlength/></prop></propfind>"#),
        )?;
        let mut body = String::new();
        response.take(LIST_LIMIT + 1).read_to_string(&mut body)?;
        if body.len() as u64 > LIST_LIMIT {
            return Err(invalid("WebDAV 目录响应超过 4 MiB"));
        }
        parse_directory(&url, &body, children)
    }

    pub fn directory_entry(&self, path: &Path) -> io::Result<Entry> {
        self.list(path,false)?.pop().ok_or_else(||invalid("服务器未返回文件信息"))
    }

    fn download_version(
        &self,
        path: &Path,
        expected: Option<&str>,
        output: &mut impl Write,
        limit: u64,
    ) -> io::Result<()> {
        let mut request = self.request(b"GET", self.url(path, false)?);
        if let Some(tag) = expected.filter(|s| s.starts_with('"') && s.ends_with('"')) {
            request = request.header("If-Match", tag);
        }
        let mut response = Self::send(request).map_err(Self::version_error)?;
        if let (Some(tag), Some(current)) = (
            expected,
            response.headers().get("ETag").and_then(|v| v.to_str().ok()),
        ) {
            if tag != current {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "下载时云端版本已变化",
                ));
            }
        }
        let length = response.content_length();
        if length.is_some_and(|n| n > limit) {
            return Err(invalid("WebDAV 文件超过读取上限"));
        }
        let mut buffer = [0u8; 64 * 1024];
        let mut count = 0u64;
        loop {
            let n = response
                .read(&mut buffer)
                .map_err(|e| io::Error::new(io::ErrorKind::NotConnected, e))?;
            if n == 0 {
                break;
            }
            count = count.saturating_add(n as u64);
            if count > limit {
                return Err(invalid("WebDAV 文件超过读取上限"));
            }
            output.write_all(&buffer[..n])?;
        }
        if length.is_some_and(|len| len != count) {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "下载中断"));
        }
        Ok(())
    }

    pub fn put(&self, path: &Path, file: File, new: bool) -> io::Result<()> {
        self.expect_child(path)?;
        if !new {
            return Self::mutation(self.request(b"PUT", self.url(path, false)?).body(file));
        }
        // Some DAV servers ignore If-None-Match on PUT. MOVE with Overwrite: F
        // publishes the complete upload only when the requested name is still free.
        let nonce = tempfile::Builder::new()
            .prefix(".nomo-upload-")
            .rand_bytes(24)
            .tempfile()?;
        let pending = path.with_file_name(
            nonce
                .path()
                .file_name()
                .ok_or_else(|| invalid("无法创建临时名称"))?,
        );
        Self::mutation(self.request(b"PUT", self.url(&pending, false)?).body(file))?;
        let result = self.transfer(&pending, path, false, false);
        if let Err(cause) = result {
            if let Err(cleanup) = self.delete(&pending, false)
                && cleanup.kind() != io::ErrorKind::NotFound
            {
                return Err(io::Error::new(
                    cause.kind(),
                    format!("{cause}；清理 WebDAV 临时文件失败：{cleanup}"),
                ));
            }
            return Err(cause);
        }
        Ok(())
    }

    fn guarded<T>(
        &self,
        path: &Path,
        directory: bool,
        action: impl FnOnce(&str) -> io::Result<T>,
    ) -> io::Result<T> {
        let url = self.url(path, directory)?;
        let response=Self::send(self.request(b"LOCK",url.clone()).header("Depth",if directory{"infinity"}else{"0"})
            .header("Timeout","Second-300").header("Content-Type","application/xml")
            .body(r#"<lockinfo xmlns="DAV:"><lockscope><exclusive/></lockscope><locktype><write/></locktype></lockinfo>"#))?;
        let token = response
            .headers()
            .get("Lock-Token")
            .and_then(|v| v.to_str().ok())
            .filter(|s| s.starts_with('<') && s.ends_with('>'))
            .ok_or_else(|| invalid("服务器未提供写入锁，已保留两边文件"))?
            .to_owned();
        let result = action(&format!("({token})"));
        let released = Self::response(self.request(b"UNLOCK", url).header("Lock-Token", token))
            .and_then(|r| {
                if r.status() == StatusCode::NOT_FOUND || r.status() == StatusCode::CONFLICT {
                    Ok(())
                } else {
                    Self::check_response(r).map(|_| ())
                }
            });
        result.and_then(|v| released.map(|_| v))
    }
    fn version_error(e: io::Error) -> io::Error {
        if e.kind() == io::ErrorKind::AlreadyExists {
            io::Error::new(io::ErrorKind::WouldBlock, "云端版本已变化")
        } else {
            e
        }
    }
    fn checked_change(
        &self,
        path: &Path,
        etag: Option<&str>,
        expected: &str,
        body: Option<File>,
    ) -> io::Result<()> {
        self.expect_child(path)?;
        let url = self.url(path, false)?;
        let method = if body.is_some() {
            b"PUT".as_slice()
        } else {
            b"DELETE".as_slice()
        };
        let strong = etag.filter(|tag| tag.starts_with('"') && tag.ends_with('"'));
        let mut body = body;
        let sent = std::cell::Cell::new(false);
        let mut write = |lock: Option<&str>| {
            let mut request = self.request(method, url.clone());
            if let Some(tag) = strong { request = request.header("If-Match", tag); }
            if let Some(token) = lock { request = request.header("If", token); }
            if let Some(file) = body.take() { request = request.body(file); }
            sent.set(true);
            Self::mutation(request).map_err(Self::version_error)
        };
        // Some servers expose ETags but do not enforce HTTP conditions on mutations.
        // Prefer a DAV lock and verify the version while holding it.
        let result = self.guarded(path, false, |token| {
            if let Some(tag) = strong {
                if self.directory_entry(path)?.etag.as_deref() != Some(tag) {
                    return Err(io::Error::new(io::ErrorKind::WouldBlock,"云端版本已变化"));
                }
            } else {
                let mut digest = Sha256::new();
                self.download_version(path, None, &mut digest, u64::MAX)?;
                if format!("{:x}", digest.finalize()) != expected {
                    return Err(io::Error::new(io::ErrorKind::WouldBlock,"云端版本已变化"));
                }
            }
            write(Some(token))
        });
        match result {
            Err(e) if e.kind()==io::ErrorKind::Unsupported && strong.is_some() && !sent.get() => write(None),
            other => other,
        }
    }
    fn remove_empty_collection(&self, path: &Path) -> io::Result<()> {
        self.expect_child(path)?;
        self.guarded(path, true, |token| {
            if !self.list(path, true)?.is_empty() {
                return Err(invalid("云端目录已有新文件，已保留"));
            }
            Self::mutation(
                self.request(b"DELETE", self.url(path, true)?)
                    .header("If", token),
            )
        })
    }

    fn expect_child(&self, path: &Path) -> io::Result<()> {
        if path == self.root {
            Err(invalid("不能修改 WebDAV 根目录"))
        } else {
            Ok(())
        }
    }

    fn mutation(request: RequestBuilder) -> io::Result<()> {
        let response = Self::send(request)?;
        if response.status() == StatusCode::MULTI_STATUS {
            return Err(io::Error::other("WebDAV 未能完成全部文件操作，请刷新目录"));
        }
        Ok(())
    }

    pub fn mkdir(&self, path: &Path) -> io::Result<()> {
        self.expect_child(path)?;
        Self::mutation(self.request(b"MKCOL", self.url(path, true)?))
    }

    pub fn transfer(&self, from: &Path, to: &Path, directory: bool, copy: bool) -> io::Result<()> {
        if !to.starts_with(&self.root) {
            return Err(invalid("跨云端工作区复制文件时，请使用另存为"));
        }
        self.expect_child(from)?;
        self.expect_child(to)?;
        Self::mutation(
            self.request(
                if copy { b"COPY" } else { b"MOVE" },
                self.url(from, directory)?,
            )
            .header("Destination", self.url(to, directory)?.as_str())
            .header("Overwrite", "F"),
        )
    }

    pub fn delete(&self, path: &Path, directory: bool) -> io::Result<()> {
        self.expect_child(path)?;
        Self::mutation(self.request(b"DELETE", self.url(path, directory)?))
    }
}

/// Resolve a document-relative resource without letting parent segments escape the connection.
pub(crate) fn resolve(base: &Path, value: &str) -> Option<PathBuf> {
    let (root, _) = connection(base)?;
    let mut path = if value.starts_with('/') {
        root.clone()
    } else {
        base.to_owned()
    };
    if !path.starts_with(&root) || value.starts_with("//") {
        return None;
    }
    for part in value.split('/') {
        let part = percent_decode_str(part).decode_utf8().ok()?;
        match part.as_ref() {
            "." | "" => {}
            ".." if path != root => {
                path.pop();
            }
            name if valid_segment(name) => path.push(name),
            _ => return None,
        }
    }
    Some(path)
}

/// Human-readable workspace path, including for a disconnected document.
pub(crate) fn display_path(path: &Path) -> Option<String> {
    let mut parts = path.strip_prefix(namespace()?).ok()?.components();
    parts.next()?; // Connection identifier used by session records.
    let name = parts.next()?.as_os_str().to_str()?;
    let mut label = connection(path).map(|(_, config)| config.name)
        .unwrap_or_else(|| format!("WebDAV /{name}"));
    for part in parts {
        label.push('/');
        label.push_str(part.as_os_str().to_str()?);
    }
    Some(label)
}

fn parse_directory(url: &Url, body: &str, children:bool) -> io::Result<Vec<Entry>> {
    let doc = roxmltree::Document::parse_with_options(
        body,
        roxmltree::ParsingOptions {
            nodes_limit: 200_000,
            ..Default::default()
        },
    )
    .map_err(|_| invalid("WebDAV 目录响应不是有效 XML"))?;
    let named = |node: roxmltree::Node<'_, '_>, name: &str| node.has_tag_name(("DAV:", name));
    let root = doc.root_element();
    if !named(root, "multistatus") {
        return Err(invalid("服务器未返回 WebDAV 目录"));
    }
    let segments = |url: &Url| -> io::Result<Vec<String>> {
        url.path_segments()
            .into_iter()
            .flatten()
            .filter(|p| !p.is_empty())
            .map(|p| {
                percent_decode_str(p)
                    .decode_utf8()
                    .map(|s| s.into_owned())
                    .map_err(|_| invalid("无效的 WebDAV 文件名"))
            })
            .collect()
    };
    let parent = segments(url)?;
    let mut entries = Vec::new();
    let mut found_self = false;
    for response in root.children().filter(|n| named(*n, "response")) {
        let Some(href) = response
            .children()
            .find(|n| named(*n, "href"))
            .and_then(|n| n.text())
        else {return Err(invalid("WebDAV 目录项缺少地址"));};
        let child=url.join(href.trim()).map_err(|_|invalid("WebDAV 目录项地址无效"))?;
        if child.origin() != url.origin() || child.query().is_some() || child.fragment().is_some() {
            return Err(invalid("WebDAV 目录响应含其他地址"));
        }
        let parts = segments(&child)?;
        let suffix=parts.strip_prefix(parent.as_slice()).ok_or_else(||invalid("WebDAV 响应超出当前目录"))?;
        let Some(resource) = response
            .children()
            .filter(|n| named(*n, "propstat"))
            .find_map(|propstat| {
                let status = propstat.children().find(|n| named(*n, "status"))?.text()?;
                if !status.split_whitespace().nth(1)?.starts_with('2') {
                    return None;
                }
                propstat
                    .children()
                    .find(|n| named(*n, "prop"))?
                    .children()
                    .find(|n| named(*n, "resourcetype"))
            })
        else {
            return Err(invalid("WebDAV 目录响应不完整"));
        };
        let directory = resource.children().any(|n| named(n, "collection"));
        let name=match suffix {
            []=>{found_self=true;if children {if !directory{return Err(invalid("当前资源不是目录"));} continue;}parent.last().cloned().unwrap_or_default()},
            [name] if children && valid_segment(name)=>name.clone(),
            _=>return Err(invalid("WebDAV 返回了无效的子路径")),
        };
        let property = |key: &str| {
            response.children().filter(|n| named(*n, "propstat")).find_map(|stat| {
                let status = stat.children().find(|n| named(*n, "status"))?.text()?;
                if !status.split_whitespace().nth(1)?.starts_with('2') { return None; }
                stat.children().find(|n| named(*n, "prop"))?.children()
                    .find(|n| named(*n, key))?.text().map(str::trim).filter(|s| !s.is_empty())
            })
        };
        entries.push(Entry {
            name, directory, pending: false,
            etag: property("getetag").map(str::to_owned),
            modified: property("getlastmodified").map(str::to_owned),
            length: property("getcontentlength").and_then(|s| s.parse().ok()),
        });
    }
    if !found_self {
        return Err(invalid("WebDAV 根路径或当前路径不是可读取的目录"));
    }
    Ok(entries)
}
