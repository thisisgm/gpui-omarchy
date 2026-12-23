//! Disk-backed wgpu pipeline cache with envelope checksum, safe single-open read,
//! error-scoped validation, and atomic write-and-rename persistence.
use parking_lot::Mutex;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const MAX_CACHE_BYTES: u64 = 16 * 1024 * 1024;
const ENVELOPE_MAGIC: &[u8; 8] = b"GPUIPC01";
const ENVELOPE_HEADER_BYTES: usize = 16;
const MAX_ENVELOPE_BYTES: u64 = MAX_CACHE_BYTES + ENVELOPE_HEADER_BYTES as u64;
const CACHE_SUBDIR: &str = "gpui-wgpu";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) struct DiskPipelineCache {
    cache: wgpu::PipelineCache,
    path: Option<PathBuf>,
    loaded_hash: Mutex<Option<u64>>,
    saving: AtomicBool,
}

impl DiskPipelineCache {
    pub(crate) fn load(
        device: &wgpu::Device,
        adapter_info: &wgpu::AdapterInfo,
        shader_source: &str,
    ) -> Option<Arc<Self>> {
        if !device.features().contains(wgpu::Features::PIPELINE_CACHE) {
            return None;
        }
        let path = cache_path(adapter_info, shader_source);
        let decoded = path.as_deref().and_then(|p| match read_bounded_regular(p) {
            ReadOutcome::Missing => None,
            ReadOutcome::Bytes(raw) => match decode_envelope(&raw) {
                Some(payload) => Some(payload.to_vec()),
                None => {
                    // Remove corrupt, truncated, or unversioned files so the next save repairs them.
                    let _ = fs::remove_file(p);
                    None
                }
            },
            ReadOutcome::Invalid => {
                let _ = fs::remove_file(p);
                None
            }
        });

        let (cache, loaded_hash) = if let Some(payload) = decoded.as_deref() {
            let validation_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            // SAFETY: `payload` was read from a private regular file owned by the current user
            // after verifying our magic and checksum envelope, and `create_pipeline_cache` is
            // guarded by validation/OOM error scopes so any rejected cache is unlinked and
            // replaced with an empty cache before any pipeline uses it.
            let candidate = unsafe {
                device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                    label: Some("gpui_pipeline_cache"),
                    data: Some(payload),
                    fallback: true,
                })
            };
            let oom_err = gpui::block_on(oom_scope.pop());
            let val_err = gpui::block_on(validation_scope.pop());
            if let Some(err) = val_err.or(oom_err) {
                log::warn!("Discarding rejected GPU pipeline cache: {err}");
                if let Some(p) = path.as_deref() {
                    let _ = fs::remove_file(p);
                }
                let empty = create_empty_cache(device);
                (empty, None)
            } else {
                (candidate, Some(fnv1a64(payload)))
            }
        } else {
            (create_empty_cache(device), None)
        };

        Some(Arc::new(Self {
            cache,
            path,
            loaded_hash: Mutex::new(loaded_hash),
            saving: AtomicBool::new(false),
        }))
    }

    pub(crate) fn raw(&self) -> &wgpu::PipelineCache {
        &self.cache
    }

    /// Persists updated cache bytes off-thread via atomic temp-file + rename whenever
    /// the driver's cache blob differs from what was last loaded or saved.
    pub(crate) fn save_if_changed_async(self: &Arc<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        if self.saving.swap(true, Ordering::AcqRel) {
            return;
        }
        let this = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("gpu-pipeline-cache-save".into())
            .spawn(move || {
                struct ResetSaving<'a>(&'a AtomicBool);
                impl Drop for ResetSaving<'_> {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::Release);
                    }
                }
                let _reset = ResetSaving(&this.saving);

                let Some(data) = this.cache.get_data() else {
                    return;
                };
                if data.is_empty() || data.len() as u64 > MAX_CACHE_BYTES {
                    return;
                }
                let hash = fnv1a64(&data);
                if *this.loaded_hash.lock() == Some(hash) {
                    return;
                }
                let envelope = encode_envelope(&data);
                if write_atomic(&path, &envelope).is_ok() {
                    *this.loaded_hash.lock() = Some(hash);
                }
            });
        if spawned.is_err() {
            self.saving.store(false, Ordering::Release);
        }
    }
}

fn create_empty_cache(device: &wgpu::Device) -> wgpu::PipelineCache {
    // SAFETY: passing `data: None` creates an empty driver cache with no external bytes.
    unsafe {
        device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
            label: Some("gpui_pipeline_cache"),
            data: None,
            fallback: true,
        })
    }
}

enum ReadOutcome {
    Missing,
    Bytes(Vec<u8>),
    Invalid,
}

fn cache_dir() -> Option<PathBuf> {
    cache_dir_from_env(
        std::env::var_os("GPUI_PIPELINE_CACHE_DIR"),
        std::env::var_os("XDG_CACHE_HOME"),
        std::env::var_os("HOME"),
    )
}

fn cache_dir_from_env(
    override_dir: Option<std::ffi::OsString>,
    xdg_cache_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    if let Some(dir) = override_dir.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(xdg) = xdg_cache_home.filter(|v| !v.is_empty()) {
        let path = PathBuf::from(xdg);
        // XDG Base Directory Specification requires ignoring relative XDG_CACHE_HOME values.
        if path.is_absolute() {
            return Some(path.join(CACHE_SUBDIR));
        }
    }
    home.filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".cache").join(CACHE_SUBDIR))
}

fn cache_path(info: &wgpu::AdapterInfo, shader_source: &str) -> Option<PathBuf> {
    let dir = cache_dir()?;
    let mut key_bytes = Vec::with_capacity(128 + shader_source.len());
    key_bytes.extend_from_slice(info.driver.as_bytes());
    key_bytes.push(0);
    key_bytes.extend_from_slice(info.driver_info.as_bytes());
    key_bytes.push(0);
    if let Some(key) = wgpu::util::pipeline_cache_key(info) {
        key_bytes.extend_from_slice(key.as_bytes());
    }
    key_bytes.push(0);
    key_bytes.extend_from_slice(shader_source.as_bytes());
    let digest = fnv1a64(&key_bytes);
    Some(dir.join(format!(
        "pipeline-v1-{:04x}-{:04x}-{digest:016x}.bin",
        info.vendor, info.device
    )))
}

fn encode_envelope(payload: &[u8]) -> Vec<u8> {
    let checksum = fnv1a64(payload);
    let mut out = Vec::with_capacity(ENVELOPE_HEADER_BYTES + payload.len());
    out.extend_from_slice(ENVELOPE_MAGIC);
    out.extend_from_slice(&checksum.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn decode_envelope(raw: &[u8]) -> Option<&[u8]> {
    if raw.len() <= ENVELOPE_HEADER_BYTES {
        return None;
    }
    if &raw[..ENVELOPE_MAGIC.len()] != ENVELOPE_MAGIC {
        return None;
    }
    let expected = u64::from_le_bytes(raw[8..16].try_into().ok()?);
    let payload = &raw[ENVELOPE_HEADER_BYTES..];
    if payload.len() as u64 > MAX_CACHE_BYTES {
        return None;
    }
    (fnv1a64(payload) == expected).then_some(payload)
}

fn read_bounded_regular(path: &Path) -> ReadOutcome {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let file = match opts.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return ReadOutcome::Missing,
        Err(_) => return ReadOutcome::Invalid,
    };
    let Ok(meta) = file.metadata() else {
        return ReadOutcome::Invalid;
    };
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_ENVELOPE_BYTES {
        return ReadOutcome::Invalid;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: `geteuid` is thread-safe and has no preconditions.
        if meta.uid() != unsafe { libc::geteuid() } {
            return ReadOutcome::Invalid;
        }
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    let Ok(_) = file.take(MAX_ENVELOPE_BYTES + 1).read_to_end(&mut buf) else {
        return ReadOutcome::Invalid;
    };
    if buf.is_empty() || buf.len() as u64 > MAX_ENVELOPE_BYTES {
        return ReadOutcome::Invalid;
    }
    ReadOutcome::Bytes(buf)
}

fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    fs::create_dir_all(parent)?;
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".tmp.{pid}.{seq}"));
    let tmp_path = PathBuf::from(tmp);
    write_atomic_via_tmp(path, &tmp_path, data)
}

fn write_atomic_via_tmp(path: &Path, tmp_path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    // Open before installing cleanup so a `create_new` collision never unlinks another writer's file.
    let mut file = opts.open(tmp_path)?;
    let write_res = (|| -> std::io::Result<()> {
        file.write_all(data)?;
        file.flush()?;
        drop(file);
        fs::rename(tmp_path, path)
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(tmp_path);
    }
    write_res
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn envelope_round_trip_and_corruption_rejection() {
        let payload = b"compiled-pipeline-blob-v1";
        let mut encoded = encode_envelope(payload);
        assert_eq!(decode_envelope(&encoded), Some(payload.as_slice()));

        // Flip a payload byte -> rejected.
        let mut bad_payload = encoded.clone();
        bad_payload[ENVELOPE_HEADER_BYTES + 3] ^= 0x01;
        assert_eq!(decode_envelope(&bad_payload), None);

        // Corrupt magic -> rejected.
        encoded[0] = b'X';
        assert_eq!(decode_envelope(&encoded), None);

        // Truncated or empty payload -> rejected.
        assert_eq!(decode_envelope(b"GPUIPC01"), None);
        assert_eq!(decode_envelope(&encode_envelope(b"")), None);
    }

    #[test]
    fn cache_dir_ignores_relative_xdg_cache_home() {
        let dir = cache_dir_from_env(
            None,
            Some(OsString::from("relative/cache")),
            Some(OsString::from("/home/tester")),
        );
        assert_eq!(dir, Some(PathBuf::from("/home/tester/.cache/gpui-wgpu")));

        let abs = cache_dir_from_env(
            None,
            Some(OsString::from("/var/cache/tester")),
            Some(OsString::from("/home/tester")),
        );
        assert_eq!(abs, Some(PathBuf::from("/var/cache/tester/gpui-wgpu")));
    }

    #[test]
    fn write_atomic_round_trip_and_collision_preserves_existing_tmp() {
        let dir = std::env::temp_dir().join(format!(
            "gpui-pipeline-cache-test-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("cache.bin");
        let payload = encode_envelope(b"hello-pipelines");
        write_atomic(&target, &payload).unwrap();
        match read_bounded_regular(&target) {
            ReadOutcome::Bytes(raw) => {
                assert_eq!(decode_envelope(&raw), Some(&b"hello-pipelines"[..]))
            }
            _ => panic!("expected regular cache bytes"),
        }

        // Pre-existing temp file must survive a `create_new` collision.
        let colliding_tmp = dir.join("cache.bin.tmp.existing");
        fs::write(&colliding_tmp, b"other-writer").unwrap();
        assert!(write_atomic_via_tmp(&target, &colliding_tmp, &payload).is_err());
        assert_eq!(fs::read(&colliding_tmp).unwrap(), b"other-writer");

        #[cfg(unix)]
        {
            let link = dir.join("symlink.bin");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(matches!(read_bounded_regular(&link), ReadOutcome::Invalid));
            let _ = fs::remove_file(&link);
        }

        let _ = fs::remove_file(&colliding_tmp);
        let _ = fs::remove_file(&target);
        let _ = fs::remove_dir(&dir);
    }
}
