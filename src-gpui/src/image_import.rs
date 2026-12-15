//! 用户选择的本地图片导入。逐文件预检和复制，只持有固定读缓冲，不保留图片缓存。
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs::{self, File, OpenOptions}, io::{Read, Write}, path::{Path, PathBuf}, sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}}};
#[path = "image_upload.rs"]
mod upload;
pub(crate) use upload::test_connection;

pub(crate) fn defaults()->Value {json!({"imageInsertStrategy":"copy-assets","uploadProvider":"picgo","picgoServerUrl":"http://127.0.0.1:36677/upload","picgoCoreCommand":"picgo","picgoCoreConfigPath":"","defaultImageWidth":"","defaultImageAlign":"none"})}

#[derive(Clone)]
pub(crate) struct ImageSettings {
    pub strategy:String,pub width:String,pub align:String,
    pub provider:String,pub server:String,pub command:String,pub config:String,
}
impl ImageSettings {
    pub fn read(value:&Value)->Self {
        Self {strategy:value.get("imageInsertStrategy").and_then(Value::as_str).unwrap_or("copy-assets").into(),
            provider:value.get("uploadProvider").and_then(Value::as_str).unwrap_or("picgo").into(),
            server:value.get("picgoServerUrl").and_then(Value::as_str).unwrap_or("http://127.0.0.1:36677/upload").into(),
            command:value.get("picgoCoreCommand").and_then(Value::as_str).unwrap_or("picgo").into(),
            config:value.get("picgoCoreConfigPath").and_then(Value::as_str).unwrap_or("").into(),
            width:value.get("defaultImageWidth").and_then(Value::as_str).and_then(normalize_width).unwrap_or_default(),
            align:value.get("defaultImageAlign").and_then(Value::as_str).filter(|v|matches!(*v,"none"|"left"|"center"|"right")).unwrap_or("none").into()}
    }
}
pub(crate) fn normalize_width(value:&str)->Option<String> {
    let value=value.trim();if value.is_empty(){return Some(String::new());}
    let percent=value.ends_with('%');
    let digits=if percent {value.strip_suffix('%')?}else{value.strip_suffix("px").unwrap_or(value)};
    if digits.is_empty() || !digits.bytes().all(|b|b.is_ascii_digit()){return None;}
    let number=digits.parse::<u64>().ok()?.clamp(1,if percent{100}else{2400});
    Some(format!("{number}{}",if percent{"%"}else{"px"}))
}

#[derive(Clone,Default)]
pub(crate) struct ImportCancellation(Arc<ImportProgress>);
#[derive(Default)]
struct ImportProgress { cancelled: AtomicBool, created: AtomicUsize }
impl ImportCancellation {
    pub fn cancel(&self){self.0.cancelled.store(true,Ordering::Release);}
    pub fn cancelled(&self)->bool{self.0.cancelled.load(Ordering::Acquire)}
    pub fn created_resources(&self)->usize{self.0.created.load(Ordering::Acquire)}
    fn record_resource(&self){self.0.created.fetch_add(1,Ordering::Release);}
    fn check(&self)->Result<(),String>{if self.cancelled(){Err("图片导入已取消".into())}else{Ok(())}}
}
pub(crate) struct ImportedImage {pub src:String,pub alt:String,pub created:bool}
pub(crate) struct ImportBatch {pub images:Vec<ImportedImage>,pub failed:usize,pub errors:Vec<String>}

/// 剪贴板字节只在一次导入期间共享，不放入文档状态或常驻缓存。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ImageInput {
    File(PathBuf),
    Bytes { name: String, bytes: Arc<[u8]> },
}
pub(crate) const MAX_BATCH_FILES: usize = 32;
pub(crate) const MAX_BATCH_BYTES: usize = 64 * 1024 * 1024;

pub(crate) fn validate_inputs(inputs: &[ImageInput]) -> Result<(), String> {
    if inputs.len() > MAX_BATCH_FILES { return Err("一次最多导入 32 张图片".into()); }
    let bytes = inputs.iter().try_fold(0usize, |total, input| match input {
        ImageInput::Bytes { bytes, .. } if bytes.len() as u64 > crate::images::MAX_INPUT_BYTES =>
            Err("图片超过 32 MiB 输入预算".to_string()),
        ImageInput::Bytes { bytes, .. } => total.checked_add(bytes.len()).ok_or("图片输入过大".into()),
        ImageInput::File(_) => Ok(total),
    })?;
    if bytes > MAX_BATCH_BYTES { return Err("一次粘贴最多接收 64 MiB 图片数据".into()); }
    Ok(())
}

/// 临时目录只保存本次收到的图片；逐项释放，不递归清理未知文件。
struct InputFiles { paths: Vec<(PathBuf, String)>, directory: Option<PathBuf>, owned: Vec<PathBuf> }
impl Drop for InputFiles {
    fn drop(&mut self) {
        for path in &self.owned { let _ = fs::remove_file(path); }
        if let Some(directory) = &self.directory { let _ = fs::remove_dir(directory); }
    }
}
fn materialize(inputs: Vec<ImageInput>, cancel: &ImportCancellation) -> Result<InputFiles, String> {
    validate_inputs(&inputs)?;
    let mut files = InputFiles { paths: Vec::new(), directory: None, owned: Vec::new() };
    for (index, input) in inputs.into_iter().enumerate() {
        cancel.check()?;
        match input {
            ImageInput::File(path) => {
                let alt = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                files.paths.push((path, alt));
            }
            ImageInput::Bytes { name, bytes } => {
                if files.directory.is_none() {
                    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
                    let directory = std::env::temp_dir().join(format!("nomo-image-input-{}-{stamp}", std::process::id()));
                    fs::create_dir(&directory).map_err(|e| format!("创建图片临时目录失败：{e}"))?;
                    files.directory = Some(directory);
                }
                let name = safe_segment(&name);
                let path = files.directory.as_ref().unwrap().join(format!("{index}-{name}"));
                let mut file = OpenOptions::new().write(true).create_new(true).open(&path).map_err(|e| e.to_string())?;
                files.owned.push(path.clone());
                for chunk in bytes.chunks(64 * 1024) { cancel.check()?; file.write_all(chunk).map_err(|e| e.to_string())?; }
                file.sync_all().map_err(|e| e.to_string())?;
                files.paths.push((path, name));
            }
        }
    }
    Ok(files)
}

pub(crate) fn import_inputs(inputs: Vec<ImageInput>, document: &Path, settings: &ImageSettings, cancel: &ImportCancellation) -> Result<ImportBatch, String> {
    if settings.strategy == crate::embedded_images::STRATEGY {
        validate_inputs(&inputs)?;
        let mut images = Vec::with_capacity(inputs.len());
        for input in inputs {
            cancel.check()?;
            let (src, alt) = match input {
                ImageInput::File(path) => (crate::embedded_images::from_path(&path)?,
                    path.file_name().unwrap_or_default().to_string_lossy().into_owned()),
                ImageInput::Bytes { name, bytes } => (crate::embedded_images::encode(&bytes)?, name),
            };
            images.push(ImportedImage { src, alt, created: false });
        }
        cancel.check()?;
        return Ok(ImportBatch { images, failed: 0, errors: vec![] });
    }
    let files = materialize(inputs, cancel)?;
    if settings.strategy == "upload" {
        let mut batch = ImportBatch { images: Vec::new(), failed: 0, errors: Vec::new() };
        for (path, alt) in &files.paths {
            cancel.check()?;
            match validate_image(path).and_then(|_| upload::upload(path, settings, cancel)) {
                Ok(src) => {
                    cancel.record_resource();
                    batch.images.push(ImportedImage { src, created: true, alt: alt.clone() });
                }
                Err(error) => { cancel.check()?; batch.failed += 1; if batch.errors.len() < 4 { batch.errors.push(error); } }
            }
        }
        return Ok(batch);
    }
    import(&files.paths, document, settings, cancel)
}

pub(crate) fn supported(path:&Path)->bool {path.extension().and_then(|s|s.to_str()).is_some_and(|s|matches!(s.to_ascii_lowercase().as_str(),"png"|"jpg"|"jpeg"|"gif"|"webp"|"bmp"|"svg"))}
fn markdown_src(prefix:&str,name:&str)->String {
    let encode=|part:&str|part.bytes().map(|byte|if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte){(byte as char).to_string()}else{format!("%{byte:02X}")}).collect::<String>();
    let prefix=prefix.split('/').map(encode).collect::<Vec<_>>().join("/");
    format!("{prefix}{}",encode(name))
}

fn copy_digest(mut input: File, mut output: impl Write, cancel: &ImportCancellation) -> Result<[u8; 32], String> {
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    let mut bytes = 0;
    loop {
        cancel.check()?;
        let n = input.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 { break; }
        bytes += n as u64;
        if bytes > crate::images::MAX_INPUT_BYTES { return Err("图片超过 32 MiB 输入预算".into()); }
        digest.update(&buffer[..n]);
        output.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
    }
    Ok(digest.finalize().into())
}

fn fingerprint(path: &Path, cancel: &ImportCancellation) -> Result<[u8; 32], String> {
    copy_digest(File::open(path).map_err(|e| e.to_string())?, std::io::sink(), cancel)
}

fn safe_segment(value:&str)->String {
    let value:String=value.trim().chars().map(|ch|if ch.is_control() || ch.is_whitespace() || "\\/:*?\"<>|".contains(ch){'-'}else{ch}).collect();
    let value=value.trim_matches(['.',' ','-']);if value.is_empty(){"image".into()}else{value.into()}
}

fn validate_image(path: &Path) -> Result<(), String> { validate_image_as(path, path) }

fn validate_image_as(path: &Path, source_name: &Path) -> Result<(), String> {
    if !supported(source_name){return Err("仅支持 PNG、JPEG、GIF、WebP、BMP 和 SVG 图片".into());}
    let metadata=fs::metadata(path).map_err(|e|format!("无法读取图片：{e}"))?;
    if !metadata.is_file() || metadata.len()==0 || metadata.len()>crate::images::MAX_INPUT_BYTES{return Err("图片为空或超过 32 MiB 输入预算".into());}
    if source_name.extension().and_then(|s| s.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("svg")) {
        use std::io::Read;
        let mut encoded = Vec::new();
        fs::File::open(path).map_err(|e| e.to_string())?.take(crate::images::MAX_SVG_BYTES as u64 + 1)
            .read_to_end(&mut encoded).map_err(|e| e.to_string())?;
        return crate::images::validate_svg(&encoded);
    }
    let mut reader=image::ImageReader::open(path).map_err(|e|e.to_string())?.with_guessed_format().map_err(|e|e.to_string())?;
    let mut limits=image::Limits::default();limits.max_alloc=Some(crate::images::MAX_DECODE_BYTES);limits.max_image_width=Some(32768);limits.max_image_height=Some(32768);reader.limits(limits);
    let decoder=reader.into_decoder().map_err(|e|format!("图片格式不支持或内容损坏：{e}"))?;
    use image::ImageDecoder;
    let (width,height)=decoder.dimensions();
    if width==0 || height==0 || width>32768 || height>32768 || u64::from(width)*u64::from(height)>crate::images::MAX_INPUT_PIXELS || decoder.total_bytes()>crate::images::MAX_DECODE_BYTES {return Err("图片超过现有尺寸或解码资源预算".into());}
    drop(decoder);
    Ok(())
}

/// 只比较普通文件。候选名即使符合哈希格式，也必须核实完整内容。
fn same_image(path: &Path, length: u64, hash: [u8; 32], cancel: &ImportCancellation) -> Result<Option<bool>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(meta.len() == length && fingerprint(path, cancel)? == hash)),
        Ok(_) => Err(format!("图片资源位置不是普通文件：{}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// 保留旧版允许多篇笔记共用任意文件名的本地行为。
fn matching_legacy_image(directory: &Path, length: u64, hash: [u8; 32], hex: &str,
                         cancel: &ImportCancellation) -> Result<Option<String>, String> {
    for entry in fs::read_dir(directory).map_err(|e| e.to_string())? {
        cancel.check()?;
        let entry = entry.map_err(|e| e.to_string())?;
        let filename = entry.file_name();
        let Some(filename) = filename.to_str() else { continue };
        if !supported(&entry.path()) || !entry.file_type().is_ok_and(|kind| kind.is_file()) { continue; }
        if let Some(stem) = filename.strip_prefix("nomo-img-").and_then(|s| s.rsplit_once('.').map(|(s, _)| s))
            && (stem.len() == 24 || stem.len() == 64) && !hex.starts_with(stem) { continue; }
        if entry.metadata().is_ok_and(|m| m.len() == length)
            && fingerprint(&entry.path(), cancel).is_ok_and(|other| other == hash) {
            return Ok(Some(filename.to_owned()));
        }
    }
    Ok(None)
}

fn snapshot_for_import(path: &Path, directory: Option<&Path>, hash: [u8; 32],
                       cancel: &ImportCancellation) -> Result<tempfile::NamedTempFile, String> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".nomo-import-");
    #[cfg(unix)]
    if directory.is_some() {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o666));
    }
    let mut snapshot = match directory { Some(dir) => builder.tempfile_in(dir), None => builder.tempfile() }
        .map_err(|e| e.to_string())?;
    if copy_digest(File::open(path).map_err(|e| e.to_string())?, &mut snapshot, cancel)? != hash {
        return Err("图片在导入期间发生变化，请重试".into());
    }
    validate_image_as(snapshot.path(), path)?;
    snapshot.as_file().sync_all().map_err(|e| e.to_string())?;
    cancel.check()?;
    Ok(snapshot)
}

fn import_one(path: &Path, alt: &str, directory: &Path, prefix: &str, dav: Option<&crate::webdav::offline::Offline>,
              cancel: &ImportCancellation) -> Result<ImportedImage, String> {
    cancel.check()?;
    validate_image(path)?;
    let length = fs::metadata(path).map_err(|e| e.to_string())?.len();
    let hash = fingerprint(path, cancel)?;
    let hex = format!("{:x}", sha2::digest::Output::<Sha256>::from(hash));
    let extension = path.extension().and_then(|s| s.to_str()).ok_or("图片扩展名无效")?.to_ascii_lowercase();
    let short_name = format!("nomo-img-{}.{extension}", &hex[..24]);
    let full_name = format!("nomo-img-{hex}.{extension}");
    let imported = |name: &str, created: bool| ImportedImage {
        created,
        src: markdown_src(prefix, name),
        alt: alt.to_owned(),
    };
    for name in [&short_name, &full_name] {
        cancel.check()?;
        let target = directory.join(name);
        let physical = if dav.is_some() {
            crate::webdav::offline::local_path(&target).map_err(|e| e.to_string())?
        } else { target.clone() };
        match same_image(&physical, length, hash, cancel)? {
            Some(true) => return Ok(imported(name, false)),
            Some(false) => continue,
            None => {}
        }
        if dav.is_none() && name == &short_name
            && let Some(legacy) = matching_legacy_image(directory, length, hash, &hex, cancel)? {
            return Ok(imported(&legacy, false));
        }
        let snapshot = snapshot_for_import(path, dav.is_none().then_some(directory), hash, cancel)?;
        let published = if let Some(dav) = dav {
            dav.put(&target, snapshot.reopen().map_err(|e| e.to_string())?, true)
        } else {
            snapshot.persist_noclobber(&target).map(|_| ()).map_err(|e| e.error)
        };
        match published {
            Ok(()) => { cancel.record_resource(); return Ok(imported(name, true)); }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // 并发写入或 WebDAV 尚未下载的占位同样占用文件名。
                let matches = if let Some(dav) = dav {
                    let existing = dav.read_file(&target).map_err(|e| format!("无法核对 {name}，请同步后重试：{e}"))?;
                    existing.metadata().map_err(|e| e.to_string())?.len() == length
                        && copy_digest(existing, std::io::sink(), cancel)? == hash
                } else { same_image(&target, length, hash, cancel)? == Some(true) };
                if matches { return Ok(imported(name, false)); }
            }
            Err(e) => return Err(format!("无法创建 {name}：{e}")),
        }
    }
    Err(format!("图片资源内容冲突：{full_name}"))
}

fn import(paths:&[(PathBuf, String)],document:&Path,settings:&ImageSettings,cancel:&ImportCancellation)->Result<ImportBatch,String> {
    let parent=document.parent().ok_or("请先保存文档")?;
    let remote = crate::webdav::is_remote(document);
    let root=if remote { parent.to_owned() } else { parent.canonicalize().map_err(|e|e.to_string())? };
    let stem=safe_segment(document.file_stem().and_then(|s|s.to_str()).unwrap_or("document"));
    let (directory,prefix)=match settings.strategy.as_str() {
        "copy-current-folder"=>(root.clone(),"./".to_string()),
        "copy-assets"=>(root.join("assets"),"./assets/".into()),
        "copy-document-assets"=>{let name=format!("{stem}.assets");(root.join(&name),format!("./{name}/"))},
        "upload"=>return Err("当前配置为图片上传，请在设置中切换为本地复制策略".into()),
        _=>return Err("图片复制策略无效，请在设置中重新选择".into()),
    };
    cancel.check()?;
    let dav = if remote { Some(crate::webdav::offline::Offline::for_path(&root).map_err(|e| e.to_string())?) } else { None };
    let directory = if let Some(dav) = &dav {
        if directory != root {
            match dav.directory_entry(&directory) {
                Ok(entry) if entry.directory && !entry.pending => {}
                Ok(entry) if entry.directory => return Err("图片目录尚未下载，请同步后重试".into()),
                Ok(_) => return Err("图片资源目录已被文件占用".into()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => match dav.mkdir(&directory) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dav.directory_entry(&directory).is_ok_and(|e| e.directory && !e.pending) => {}
                    Err(e) => return Err(e.to_string()),
                },
                Err(e) => return Err(e.to_string()),
            }
        }
        directory
    } else {
        fs::create_dir_all(&directory).map_err(|e|format!("创建图片资源目录失败：{e}"))?;
        let directory = directory.canonicalize().map_err(|e|e.to_string())?;
        if !directory.starts_with(&root){return Err("图片资源目录指向文档目录之外，已取消导入".into());}
        directory
    };
    let mut result=ImportBatch{images:Vec::new(),failed:0,errors:Vec::new()};
    for (path, alt) in paths {
        cancel.check()?;
        match import_one(path,alt,&directory,&prefix,dav.as_ref(),cancel) {
            Ok(image)=>result.images.push(image),
            Err(error)=>{cancel.check()?;result.failed+=1;if result.errors.len()<4{result.errors.push(format!("{}：{error}",path.file_name().unwrap_or_default().to_string_lossy()));}}
        }
    }
    Ok(result)
}

#[test]
fn base64_import_needs_no_document_and_extract_deduplicates_original() {
    use image::ImageEncoder;
    let root = tempfile::tempdir().unwrap();
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png).write_image(&[20,16,120,255],1,1,image::ExtendedColorType::Rgba8).unwrap();
    let file = root.path().join("相片.png");
    fs::write(&file, &png).unwrap();
    let clipboard = ImageInput::Bytes { name: "clipboard.png".into(), bytes: png.clone().into() };
    let mut settings = ImageSettings::read(&defaults());
    assert_eq!(settings.strategy, "copy-assets");
    settings.strategy = crate::embedded_images::STRATEGY.into();
    let cancel = ImportCancellation::default();
    let batch = import_inputs(vec![ImageInput::File(file.clone()),clipboard.clone()], Path::new(""), &settings, &cancel).unwrap();
    assert_eq!(batch.images.iter().map(|i|i.alt.as_str()).collect::<Vec<_>>(),["相片.png","clipboard.png"]);
    assert_eq!(cancel.created_resources(),0);
    assert_eq!(batch.images[0].src, batch.images[1].src);
    assert_eq!(crate::embedded_images::original(&batch.images[0].src).unwrap(),png);
    assert_eq!(fs::read(&file).unwrap(),png);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(),1);
    assert!(import_inputs(vec![clipboard.clone(),ImageInput::Bytes{name:"bad.png".into(),bytes:Arc::from(&b"bad"[..])}],Path::new(""),&settings,&cancel).is_err());
    let batch = import_inputs(vec![clipboard.clone(),clipboard],&root.path().join("doc.md"),&ImageSettings::read(&defaults()),&cancel).unwrap();
    assert_eq!(batch.images.len(),2);
    assert_eq!(batch.images[0].src,batch.images[1].src);
    assert!(batch.images[0].created && !batch.images[1].created);
    assert_eq!(fs::read(root.path().join(&batch.images[0].src)).unwrap(),png);
}
