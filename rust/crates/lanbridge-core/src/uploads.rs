use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::config::{DEFAULT_CHUNK_SIZE, MAX_CHUNK_SIZE, MIN_CHUNK_SIZE};
use crate::db::{Database, SharedFile, UploadSession};

const TOUCH_INTERVAL: Duration = Duration::from_secs(10);
const PART_SUFFIX: &str = ".lanbridge-part";
const FREE_SPACE_HEADROOM: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DirectMeta {
    mode: String,
    part: String,
    #[serde(default)]
    save_dir: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct InitUploadResult {
    pub upload_id: String,
    pub filename: String,
    pub total_size: u64,
    pub chunk_size: usize,
    pub total_chunks: usize,
    pub uploaded_chunks: Vec<usize>,
    pub resumed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UploadStatusResult {
    pub upload_id: String,
    pub uploaded_chunks: Vec<usize>,
    pub total_chunks: usize,
    pub chunk_size: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingUploadInfo {
    pub upload_id: String,
    pub fingerprint: String,
    pub filename: String,
    pub total_size: u64,
    pub uploaded_bytes: u64,
    pub uploaded_chunks: usize,
    pub total_chunks: usize,
    pub updated_at: f64,
}

#[derive(Default)]
struct UploadCache {
    sessions: HashMap<String, UploadSession>,
    done: HashMap<String, HashSet<usize>>,
    metas: HashMap<String, Option<DirectMeta>>,
    open_files: HashMap<String, Arc<Mutex<Option<std::fs::File>>>>,
    touched: HashMap<String, Instant>,
}

const STREAM_WRITE_BUFFER_BYTES: usize = 512 * 1024;
const IDLE_HANDLE_TTL: Duration = Duration::from_secs(300);

fn write_all_at(file: &std::fs::File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_write(file, buf, offset)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::write_at(file, buf, offset)?;
        #[cfg(not(any(windows, unix)))]
        let n = {
            use std::io::{Seek, SeekFrom};
            let mut f = file;
            f.seek(SeekFrom::Start(offset))?;
            f.write(buf)?
        };
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "写入接收文件返回 0 字节",
            ));
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

#[derive(Clone)]
pub struct ResumableUploadManager {
    db: Database,
    cache: Arc<Mutex<UploadCache>>,
}

pub fn sanitize_filename(name: &str) -> String {
    let normalized = name.replace('\\', "/");
    let base = normalized.rsplit('/').next().unwrap_or("").trim();
    let mut cleaned: String = base
        .chars()
        .map(|ch| {
            if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                || (ch as u32) < 0x20
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        cleaned = format!("file_{}", &Uuid::new_v4().simple().to_string()[..8]);
    }
    cleaned.chars().take(200).collect()
}

fn set_hidden(path: &Path, hidden: bool) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
            INVALID_FILE_ATTRIBUTES,
        };
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let attrs = GetFileAttributesW(wide.as_ptr());
            if attrs != INVALID_FILE_ATTRIBUTES {
                let next = if hidden {
                    attrs | FILE_ATTRIBUTE_HIDDEN
                } else {
                    let cleared = attrs & !FILE_ATTRIBUTE_HIDDEN;
                    if cleared == 0 {
                        FILE_ATTRIBUTE_NORMAL
                    } else {
                        cleared
                    }
                };
                SetFileAttributesW(wide.as_ptr(), next);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (path, hidden);
    }
}

fn pick_unique_dest_path(dest_dir: &Path, clean_name: &str) -> std::io::Result<(String, PathBuf)> {
    std::fs::create_dir_all(dest_dir)?;
    let candidate = dest_dir.join(clean_name);
    if !candidate.exists() {
        return Ok((clean_name.to_string(), candidate));
    }
    let path_obj = Path::new(clean_name);
    let stem = path_obj
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(clean_name);
    let ext = path_obj
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    let mut idx = 1usize;
    loop {
        let alt_name = format!("{stem} ({idx}){ext}");
        let alt_path = dest_dir.join(&alt_name);
        if !alt_path.exists() {
            return Ok((alt_name, alt_path));
        }
        idx += 1;
    }
}

fn move_file_cross_device(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut last_rename_err = None;
    for attempt in 0..8 {
        match std::fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) => {
                // On Windows, Defender (WdFilter.sys) or Explorer may briefly hold a shared handle
                // for a few tens of milliseconds right after CloseHandle; retry rename before copying.
                let transient_lock = e.kind() == std::io::ErrorKind::PermissionDenied
                    || e.raw_os_error() == Some(32)
                    || e.raw_os_error() == Some(5);
                last_rename_err = Some(e);
                if transient_lock && attempt < 7 {
                    std::thread::sleep(Duration::from_millis(40 * (attempt as u64 + 1)));
                    continue;
                }
                break;
            }
        }
    }
    match std::fs::copy(src, dst) {
        Ok(_) => {
            let _ = std::fs::remove_file(src);
            Ok(())
        }
        Err(copy_err) => Err(last_rename_err.unwrap_or(copy_err)),
    }
}

impl ResumableUploadManager {
    pub fn new(db: Database) -> Self {
        Self {
            db,
            cache: Arc::new(Mutex::new(UploadCache::default())),
        }
    }

    fn session_dir(&self, upload_id: &str) -> PathBuf {
        let safe: String = upload_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        self.db.tmp_dir.join(safe)
    }

    fn chunk_path(&self, upload_id: &str, index: usize) -> PathBuf {
        self.session_dir(upload_id)
            .join(format!("chunk_{index:07}"))
    }

    fn meta_path(&self, upload_id: &str) -> PathBuf {
        self.session_dir(upload_id).join("meta.json")
    }

    fn journal_path(&self, upload_id: &str) -> PathBuf {
        self.session_dir(upload_id).join("done.bin")
    }

    fn session(&self, upload_id: &str) -> Option<UploadSession> {
        {
            let guard = self.cache.lock().unwrap();
            if let Some(s) = guard.sessions.get(upload_id) {
                return Some(s.clone());
            }
        }
        let row = self.db.get_upload_session(upload_id).ok().flatten()?;
        let mut guard = self.cache.lock().unwrap();
        guard.sessions.insert(upload_id.to_string(), row.clone());
        Some(row)
    }

    fn meta(&self, upload_id: &str) -> Option<DirectMeta> {
        {
            let guard = self.cache.lock().unwrap();
            if let Some(cached) = guard.metas.get(upload_id) {
                return cached.clone();
            }
        }
        let loaded = std::fs::read_to_string(self.meta_path(upload_id))
            .ok()
            .and_then(|s| serde_json::from_str::<DirectMeta>(&s).ok())
            .filter(|m| m.mode == "direct" && !m.part.is_empty());
        let mut guard = self.cache.lock().unwrap();
        guard.metas.insert(upload_id.to_string(), loaded.clone());
        loaded
    }

    fn load_done_locked(
        &self,
        guard: &mut UploadCache,
        upload_id: &str,
        total_chunks: usize,
    ) -> HashSet<usize> {
        if let Some(set) = guard.done.get(upload_id) {
            return set.clone();
        }
        let mut set = HashSet::new();
        if let Ok(raw) = std::fs::read(self.journal_path(upload_id)) {
            for chunk in raw.chunks_exact(4) {
                let idx = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as usize;
                if idx < total_chunks {
                    set.insert(idx);
                }
            }
        }
        guard.done.insert(upload_id.to_string(), set.clone());
        set
    }

    fn close_open_file(&self, upload_id: &str) {
        let slot = {
            let mut guard = self.cache.lock().unwrap();
            guard.open_files.remove(upload_id)
        };
        if let Some(lock) = slot {
            if let Ok(mut file_opt) = lock.lock() {
                if let Some(mut file) = file_opt.take() {
                    let _ = file.flush();
                    drop(file);
                }
            }
        }
    }

    fn prune_idle_open_files(&self) {
        let now = Instant::now();
        let stale_ids: Vec<String> = {
            let guard = self.cache.lock().unwrap();
            guard
                .open_files
                .keys()
                .filter(|id| {
                    guard
                        .touched
                        .get(*id)
                        .map(|t| now.duration_since(*t) >= IDLE_HANDLE_TTL)
                        .unwrap_or(false)
                })
                .cloned()
                .collect()
        };
        for id in stale_ids {
            self.close_open_file(&id);
        }
    }

    fn get_or_open_part_file(
        &self,
        upload_id: &str,
        part: &Path,
    ) -> Result<Arc<Mutex<Option<std::fs::File>>>, String> {
        {
            let guard = self.cache.lock().unwrap();
            if let Some(existing) = guard.open_files.get(upload_id) {
                return Ok(existing.clone());
            }
        }
        if !part.is_file() {
            return Err("接收文件已被删除，请重新选择文件上传".to_string());
        }
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(part)
            .map_err(|e| format!("打开接收文件失败: {e}"))?;
        let slot = Arc::new(Mutex::new(Some(opened)));
        let mut guard = self.cache.lock().unwrap();
        let entry = guard
            .open_files
            .entry(upload_id.to_string())
            .or_insert_with(|| slot.clone());
        Ok(entry.clone())
    }

    fn forget(&self, upload_id: &str) {
        self.close_open_file(upload_id);
        let mut guard = self.cache.lock().unwrap();
        guard.sessions.remove(upload_id);
        guard.done.remove(upload_id);
        guard.metas.remove(upload_id);
        guard.touched.remove(upload_id);
    }

    fn touch(&self, upload_id: &str) {
        let now = Instant::now();
        {
            let mut guard = self.cache.lock().unwrap();
            if let Some(prev) = guard.touched.get(upload_id) {
                if now.duration_since(*prev) < TOUCH_INTERVAL {
                    return;
                }
            }
            guard.touched.insert(upload_id.to_string(), now);
        }
        self.prune_idle_open_files();
        self.db.touch_upload_session(upload_id);
    }

    pub fn expected_size(
        index: usize,
        total_chunks: usize,
        chunk_size: usize,
        total_size: u64,
    ) -> u64 {
        if total_size == 0 {
            return 0;
        }
        if index + 1 == total_chunks {
            total_size.saturating_sub((index as u64) * (chunk_size as u64))
        } else {
            chunk_size as u64
        }
    }

    fn scan_uploaded_chunks(
        &self,
        upload_id: &str,
        total_chunks: usize,
        chunk_size: usize,
        total_size: u64,
    ) -> Vec<usize> {
        if let Some(meta) = self.meta(upload_id) {
            if !Path::new(&meta.part).is_file() {
                let mut guard = self.cache.lock().unwrap();
                guard.done.insert(upload_id.to_string(), HashSet::new());
                let _ = std::fs::remove_file(self.journal_path(upload_id));
                return Vec::new();
            }
            let mut guard = self.cache.lock().unwrap();
            let mut list: Vec<usize> = self
                .load_done_locked(&mut guard, upload_id, total_chunks)
                .into_iter()
                .collect();
            list.sort_unstable();
            return list;
        }

        let sdir = self.session_dir(upload_id);
        if !sdir.is_dir() {
            return Vec::new();
        }
        let mut done = Vec::new();
        for idx in 0..total_chunks {
            let p = self.chunk_path(upload_id, idx);
            if let Ok(md) = std::fs::metadata(&p) {
                let expected = Self::expected_size(idx, total_chunks, chunk_size, total_size);
                if md.is_file() && (total_size == 0 || md.len() == expected) {
                    done.push(idx);
                }
            }
        }
        done
    }

    fn uploaded_count(
        &self,
        upload_id: &str,
        total_chunks: usize,
        chunk_size: usize,
        total_size: u64,
    ) -> usize {
        if self.meta(upload_id).is_some() {
            let mut guard = self.cache.lock().unwrap();
            return self
                .load_done_locked(&mut guard, upload_id, total_chunks)
                .len();
        }
        self.scan_uploaded_chunks(upload_id, total_chunks, chunk_size, total_size)
            .len()
    }

    pub fn init_upload(
        &self,
        fingerprint: &str,
        filename: &str,
        total_size: u64,
        chunk_size: usize,
        mime_type: &str,
        source: &str,
    ) -> Result<InitUploadResult, String> {
        let clean_name = sanitize_filename(filename);
        let mime = if mime_type.trim().is_empty() {
            mime_guess::from_path(&clean_name)
                .first_or_octet_stream()
                .to_string()
        } else {
            mime_type.trim().to_string()
        };

        let raw_cs = if chunk_size == 0 {
            DEFAULT_CHUNK_SIZE
        } else {
            chunk_size
        };
        let cs = raw_cs.clamp(MIN_CHUNK_SIZE, MAX_CHUNK_SIZE);
        let total_chunks = if total_size > 0 {
            total_size.div_ceil(cs as u64).max(1) as usize
        } else {
            1
        };

        if let Ok(Some(existing)) = self.db.find_upload_session_by_fingerprint(fingerprint) {
            if existing.total_size == total_size {
                let _ = std::fs::create_dir_all(self.session_dir(&existing.upload_id));
                let uploaded = self.scan_uploaded_chunks(
                    &existing.upload_id,
                    existing.total_chunks,
                    existing.chunk_size,
                    total_size,
                );
                let restart = existing.chunk_size != cs
                    && (uploaded.len() as u64) * (existing.chunk_size as u64) <= 64 * 1024 * 1024;
                if restart {
                    let _ = self.cancel_upload(&existing.upload_id);
                } else {
                    self.db.touch_upload_session(&existing.upload_id);
                    return Ok(InitUploadResult {
                        upload_id: existing.upload_id,
                        filename: existing.filename,
                        total_size,
                        chunk_size: existing.chunk_size,
                        total_chunks: existing.total_chunks,
                        resumed: !uploaded.is_empty(),
                        uploaded_chunks: uploaded,
                    });
                }
            }
        }

        let save_dir = self.db.get_save_dir();
        if let Ok(free) = fs2::available_space(&save_dir) {
            if total_size > free.saturating_sub(FREE_SPACE_HEADROOM) {
                return Err(format!(
                    "接收目录所在磁盘空间不足：需要 {:.1} GB，可用 {:.1} GB。请在电脑端更换保存目录",
                    total_size as f64 / (1024.0 * 1024.0 * 1024.0),
                    free as f64 / (1024.0 * 1024.0 * 1024.0)
                ));
            }
        }

        let upload_id = Uuid::new_v4().simple().to_string();
        let sdir = self.session_dir(&upload_id);
        std::fs::create_dir_all(&sdir).map_err(|e| format!("创建临时目录失败: {e}"))?;

        let part_path = save_dir.join(format!(".{clean_name}.{:.8}{PART_SUFFIX}", upload_id));
        let part_file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&part_path)
            .map_err(|e| format!("创建接收文件失败: {e}"))?;
        set_hidden(&part_path, true);

        let meta = DirectMeta {
            mode: "direct".to_string(),
            part: part_path.to_string_lossy().to_string(),
            save_dir: save_dir.to_string_lossy().to_string(),
        };
        let meta_bytes =
            serde_json::to_vec(&meta).map_err(|e| format!("序列化上传元数据失败: {e}"))?;
        std::fs::write(self.meta_path(&upload_id), meta_bytes)
            .map_err(|e| format!("写入上传元数据失败: {e}"))?;

        let session = self
            .db
            .create_upload_session(
                &upload_id,
                fingerprint,
                &clean_name,
                total_size,
                cs,
                total_chunks,
                &mime,
                source,
            )
            .map_err(|e| format!("写入上传会话失败: {e}"))?;

        let mut guard = self.cache.lock().unwrap();
        guard.sessions.insert(upload_id.clone(), session);
        guard.metas.insert(upload_id.clone(), Some(meta));
        guard.done.insert(upload_id.clone(), HashSet::new());
        guard
            .open_files
            .insert(upload_id.clone(), Arc::new(Mutex::new(Some(part_file))));
        guard.touched.insert(upload_id.clone(), Instant::now());

        Ok(InitUploadResult {
            upload_id,
            filename: clean_name,
            total_size,
            chunk_size: cs,
            total_chunks,
            uploaded_chunks: Vec::new(),
            resumed: false,
        })
    }

    pub fn get_upload_status(&self, upload_id: &str) -> Option<UploadStatusResult> {
        let session = self.session(upload_id)?;
        let uploaded = self.scan_uploaded_chunks(
            upload_id,
            session.total_chunks,
            session.chunk_size,
            session.total_size,
        );
        Some(UploadStatusResult {
            upload_id: upload_id.to_string(),
            uploaded_chunks: uploaded,
            total_chunks: session.total_chunks,
            chunk_size: session.chunk_size,
        })
    }

    /// Stream an async byte stream straight to the `.lanbridge-part` file at `index * chunk_size`
    /// with zero whole-chunk memory buffering.
    pub async fn save_chunk_stream<S, E>(
        &self,
        upload_id: &str,
        index: usize,
        mut stream: S,
    ) -> Result<u64, String>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        let session = self
            .session(upload_id)
            .ok_or_else(|| "上传会话不存在或已过期".to_string())?;
        if index >= session.total_chunks {
            return Err("分片索引超出范围".to_string());
        }
        let expected = Self::expected_size(
            index,
            session.total_chunks,
            session.chunk_size,
            session.total_size,
        );

        let Some(meta) = self.meta(upload_id) else {
            return self
                .save_legacy_chunk_stream(upload_id, index, &mut stream)
                .await;
        };

        let part = PathBuf::from(&meta.part);
        let file_slot = self.get_or_open_part_file(upload_id, &part)?;
        let base_offset = (index as u64) * (session.chunk_size as u64);

        let mut written: u64 = 0;
        let mut flush_offset = base_offset;
        let mut write_buf: Vec<u8> = Vec::with_capacity(
            (expected as usize).clamp(64 * 1024, STREAM_WRITE_BUFFER_BYTES),
        );

        let flush_chunk_buffer = |slot: Arc<Mutex<Option<std::fs::File>>>,
                                  part_path: PathBuf,
                                  uid: String,
                                  mgr: ResumableUploadManager,
                                  data: Vec<u8>,
                                  offset: u64| async move {
            tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
                let mut guard = slot
                    .lock()
                    .map_err(|_| "接收文件写入锁异常".to_string())?;
                if guard.is_none() {
                    if !part_path.is_file() {
                        return Err("接收文件已被关闭或取消".to_string());
                    }
                    let reopened = std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(&part_path)
                        .map_err(|e| format!("重新打开接收文件失败: {e}"))?;
                    *guard = Some(reopened);
                    let mut cache_guard = mgr.cache.lock().unwrap();
                    cache_guard.open_files.insert(uid, slot.clone());
                }
                let file = guard.as_ref().expect("part file open");
                write_all_at(file, &data, offset).map_err(|e| format!("写入分片失败: {e}"))?;
                let mut reused = data;
                reused.clear();
                Ok(reused)
            })
            .await
            .map_err(|e| format!("分片磁盘写入任务异常: {e}"))?
        };

        while let Some(item) = stream.next().await {
            let buf = item.map_err(|e| format!("读取上传数据失败: {e}"))?;
            if buf.is_empty() {
                continue;
            }
            let remaining = expected.saturating_sub(written) as usize;
            if remaining == 0 {
                break;
            }
            let take = buf.len().min(remaining);
            let mut slice = &buf[..take];
            written += take as u64;

            while !slice.is_empty() {
                let cap_left = STREAM_WRITE_BUFFER_BYTES.saturating_sub(write_buf.len());
                let copy_n = slice.len().min(cap_left.max(1));
                write_buf.extend_from_slice(&slice[..copy_n]);
                slice = &slice[copy_n..];

                if write_buf.len() >= STREAM_WRITE_BUFFER_BYTES {
                    let len = write_buf.len() as u64;
                    write_buf = flush_chunk_buffer(
                        file_slot.clone(),
                        part.clone(),
                        upload_id.to_string(),
                        self.clone(),
                        write_buf,
                        flush_offset,
                    )
                    .await?;
                    flush_offset += len;
                }
            }
        }

        if !write_buf.is_empty() {
            let _ = flush_chunk_buffer(
                file_slot,
                part,
                upload_id.to_string(),
                self.clone(),
                write_buf,
                flush_offset,
            )
            .await?;
        }

        if written != expected {
            return Err(format!(
                "分片数据不完整（{written}/{expected} 字节），请重试"
            ));
        }

        let uid_owned = upload_id.to_string();
        let total_chunks = session.total_chunks;
        let mgr = self.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            mgr.mark_chunk_done(&uid_owned, index, total_chunks)?;
            mgr.touch(&uid_owned);
            Ok(())
        })
        .await
        .map_err(|e| format!("记录分片状态异常: {e}"))??;
        Ok(written)
    }

    pub async fn save_chunk_bytes(
        &self,
        upload_id: &str,
        index: usize,
        data: Bytes,
    ) -> Result<u64, String> {
        let stream = futures_util::stream::once(async move { Ok::<Bytes, String>(data) });
        futures_util::pin_mut!(stream);
        self.save_chunk_stream(upload_id, index, stream).await
    }

    async fn save_legacy_chunk_stream<S, E>(
        &self,
        upload_id: &str,
        index: usize,
        stream: &mut S,
    ) -> Result<u64, String>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        let sdir = self.session_dir(upload_id);
        let _ = tokio::fs::create_dir_all(&sdir).await;
        let final_path = self.chunk_path(upload_id, index);
        let part_path = final_path.with_extension("part");
        let mut file = tokio::fs::File::create(&part_path)
            .await
            .map_err(|e| format!("写入分片失败: {e}"))?;
        let mut written: u64 = 0;
        while let Some(item) = stream.next().await {
            let buf = item.map_err(|e| format!("读取上传数据失败: {e}"))?;
            if let Err(e) = file.write_all(&buf).await {
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(format!("写入分片失败: {e}"));
            }
            written += buf.len() as u64;
        }
        file.flush()
            .await
            .map_err(|e| format!("刷新分片失败: {e}"))?;
        drop(file);
        tokio::fs::rename(&part_path, &final_path)
            .await
            .map_err(|e| format!("提交分片失败: {e}"))?;
        self.touch(upload_id);
        Ok(written)
    }

    fn mark_chunk_done(
        &self,
        upload_id: &str,
        index: usize,
        total_chunks: usize,
    ) -> Result<(), String> {
        let mut guard = self.cache.lock().unwrap();
        let mut done = self.load_done_locked(&mut guard, upload_id, total_chunks);
        if done.insert(index) {
            let mut journal = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.journal_path(upload_id))
                .map_err(|e| format!("记录上传进度失败: {e}"))?;
            journal
                .write_all(&(index as u32).to_le_bytes())
                .map_err(|e| format!("记录上传进度失败: {e}"))?;
            guard.done.insert(upload_id.to_string(), done);
        }
        Ok(())
    }

    pub fn complete_upload(&self, upload_id: &str) -> Result<SharedFile, String> {
        let session = self
            .session(upload_id)
            .ok_or_else(|| "上传会话不存在".to_string())?;
        let uploaded_count = self.uploaded_count(
            upload_id,
            session.total_chunks,
            session.chunk_size,
            session.total_size,
        );
        if uploaded_count != session.total_chunks {
            return Err(format!(
                "缺少 {} 个分片，请继续上传",
                session.total_chunks.saturating_sub(uploaded_count)
            ));
        }

        let file_id = Uuid::new_v4().simple().to_string()[..12].to_string();
        let clean_name = sanitize_filename(&session.filename);
        let save_dir = self.db.get_save_dir();

        let (final_name, target_path, actual_size) = if let Some(meta) = self.meta(upload_id) {
            // Close the persistent open handle BEFORE truncating/unhiding/renaming on Windows.
            self.close_open_file(upload_id);
            let part = PathBuf::from(&meta.part);
            let mut size = std::fs::metadata(&part)
                .map_err(|e| format!("读取接收文件失败: {e}"))?
                .len();
            if size > session.total_size {
                let f = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&part)
                    .map_err(|e| format!("裁剪接收文件失败: {e}"))?;
                f.set_len(session.total_size)
                    .map_err(|e| format!("裁剪接收文件失败: {e}"))?;
                size = session.total_size;
            }
            if size != session.total_size {
                return Err(format!(
                    "接收文件大小不一致（{size}/{}），请重新上传",
                    session.total_size
                ));
            }
            let (fname, dst) = pick_unique_dest_path(&save_dir, &clean_name)
                .map_err(|e| format!("准备目标路径失败: {e}"))?;
            set_hidden(&part, false);
            if let Err(e) = move_file_cross_device(&part, &dst) {
                set_hidden(&part, true);
                return Err(format!("保存文件失败: {e}"));
            }
            (fname, dst, size)
        } else {
            let (fname, dst) = pick_unique_dest_path(&save_dir, &clean_name)
                .map_err(|e| format!("准备目标路径失败: {e}"))?;
            let merge_path = self.db.tmp_dir.join(format!("merge_{upload_id}.part"));
            let mut out =
                std::fs::File::create(&merge_path).map_err(|e| format!("创建合并文件失败: {e}"))?;
            let mut size: u64 = 0;
            for idx in 0..session.total_chunks {
                let mut inp = std::fs::File::open(self.chunk_path(upload_id, idx))
                    .map_err(|e| format!("读取分片 {idx} 失败: {e}"))?;
                let n = std::io::copy(&mut inp, &mut out)
                    .map_err(|e| format!("合并分片 {idx} 失败: {e}"))?;
                size += n;
            }
            out.flush().map_err(|e| format!("刷新合并文件失败: {e}"))?;
            drop(out);
            move_file_cross_device(&merge_path, &dst)
                .map_err(|e| format!("保存文件失败: {e}"))?;
            (fname, dst, size)
        };

        let _ = std::fs::remove_dir_all(self.session_dir(upload_id));
        self.db.delete_upload_session(upload_id);
        self.forget(upload_id);

        self.db
            .add_shared_file(
                &file_id,
                &final_name,
                &final_name,
                actual_size,
                &session.mime_type,
                &session.source,
                &target_path.to_string_lossy(),
            )
            .map_err(|e| format!("写入文件记录失败: {e}"))
    }

    pub fn cancel_upload(&self, upload_id: &str) -> bool {
        if self.session(upload_id).is_none() {
            return false;
        }
        self.close_open_file(upload_id);
        if let Some(meta) = self.meta(upload_id) {
            let _ = std::fs::remove_file(meta.part);
        }
        let _ = std::fs::remove_dir_all(self.session_dir(upload_id));
        self.db.delete_upload_session(upload_id);
        self.forget(upload_id);
        true
    }

    pub fn list_pending_uploads(&self) -> Vec<PendingUploadInfo> {
        let sessions = self.db.list_upload_sessions().unwrap_or_default();
        sessions
            .into_iter()
            .map(|s| {
                let count = self.uploaded_count(
                    &s.upload_id,
                    s.total_chunks,
                    s.chunk_size,
                    s.total_size,
                );
                let uploaded_bytes = ((count as u64) * (s.chunk_size as u64)).min(s.total_size);
                PendingUploadInfo {
                    upload_id: s.upload_id,
                    fingerprint: s.fingerprint,
                    filename: s.filename,
                    total_size: s.total_size,
                    uploaded_bytes,
                    uploaded_chunks: count,
                    total_chunks: s.total_chunks,
                    updated_at: s.updated_at,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn buffered_persistent_handle_streams_reopens_and_renames_cleanly() {
        let tmp_root = std::env::temp_dir().join(format!(
            "lanbridge_upload_test_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_root).unwrap();
        let db = Database::open(tmp_root.clone()).unwrap();
        let test_save_dir = tmp_root.join("received");
        std::fs::create_dir_all(&test_save_dir).unwrap();
        db.set_kv("save_dir", &test_save_dir.to_string_lossy());
        let mgr = ResumableUploadManager::new(db.clone());

        let chunk_size = 1024 * 1024; // 1 MB (> 512 KB buffer boundary)
        let total_size = 2 * (chunk_size as u64) + 333_333;
        let mut expected = vec![0u8; total_size as usize];
        for (i, b) in expected.iter_mut().enumerate() {
            *b = ((i * 31 + 17) & 0xFF) as u8;
        }

        let init = mgr
            .init_upload(
                "fp_test_buffered_1",
                "big_archive.zip",
                total_size,
                chunk_size,
                "application/zip",
                "Windows 网页",
            )
            .unwrap();
        assert_eq!(init.total_chunks, 3);

        // Stream chunk 1 out-of-order in 7 KB network fragments (crosses 512 KB buffer twice)
        let c1 = expected[chunk_size..2 * chunk_size].to_vec();
        let frags1: Vec<Result<Bytes, String>> = c1
            .chunks(7 * 1024)
            .map(|s| Ok(Bytes::copy_from_slice(s)))
            .collect();
        let st1 = futures_util::stream::iter(frags1);
        futures_util::pin_mut!(st1);
        let w1 = mgr
            .save_chunk_stream(&init.upload_id, 1, st1)
            .await
            .unwrap();
        assert_eq!(w1, chunk_size as u64);

        // Simulate idle handle eviction and retry/resume for chunk 0 and chunk 2
        mgr.close_open_file(&init.upload_id);

        let c0 = Bytes::copy_from_slice(&expected[..chunk_size]);
        let w0 = mgr.save_chunk_bytes(&init.upload_id, 0, c0).await.unwrap();
        assert_eq!(w0, chunk_size as u64);

        let c2 = Bytes::copy_from_slice(&expected[2 * chunk_size..]);
        let w2 = mgr.save_chunk_bytes(&init.upload_id, 2, c2).await.unwrap();
        assert_eq!(w2, 333_333);

        let shared = mgr.complete_upload(&init.upload_id).unwrap();
        assert_eq!(shared.size, total_size);
        let saved_bytes = std::fs::read(&shared.file_path).unwrap();
        assert_eq!(saved_bytes, expected);

        let _ = std::fs::remove_dir_all(&tmp_root);
    }
}
