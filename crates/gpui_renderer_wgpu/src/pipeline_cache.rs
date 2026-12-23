//! Disk-backed wgpu pipeline cache with atomic write-and-rename persistence.
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const MAX_CACHE_BYTES: u64 = 16 * 1024 * 1024;
const CACHE_SUBDIR: &str = "gpui-wgpu";

pub(crate) struct DiskPipelineCache {
    cache: wgpu::PipelineCache,
    path: Option<PathBuf>,
    loaded_hash: Option<u64>,
    saved: AtomicBool,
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
        let bytes = path.as_deref().and_then(read_bounded_regular);
        let loaded_hash = bytes.as_deref().map(fnv1a64);
        // SAFETY: wgpu validates the cache header and driver UUID when fallback=true,
        // discarding any stale or incompatible data safely without failing pipeline creation.
        let cache = unsafe {
            device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                label: Some("gpui_pipeline_cache"),
                data: bytes.as_deref(),
                fallback: true,
            })
        };
        Some(Arc::new(Self {
            cache,
            path,
            loaded_hash,
            saved: AtomicBool::new(false),
        }))
    }

    pub(crate) fn raw(&self) -> &wgpu::PipelineCache {
        &self.cache
    }

    /// Persists updated cache bytes off-thread via atomic temp-file + rename.
    pub(crate) fn save_if_changed_async(self: &Arc<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        if self.saved.swap(true, Ordering::AcqRel) {
            return;
        }
        // Skip driver readback and rewrite when a cache file was already loaded for this key.
        if self.loaded_hash.is_some() {
            return;
        }
        let this = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("gpu-pipeline-cache-save".into())
            .spawn(move || {
                let Some(data) = this.cache.get_data() else {
                    return;
                };
                if data.is_empty() || data.len() as u64 > MAX_CACHE_BYTES {
                    return;
                }
                let _ = write_atomic(&path, &data);
            });
    }
}

fn cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("GPUI_PIPELINE_CACHE_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join(CACHE_SUBDIR));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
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

fn read_bounded_regular(path: &std::path::Path) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_CACHE_BYTES {
        return None;
    }
    fs::read(path).ok()
}

fn write_atomic(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    fs::create_dir_all(parent)?;
    let pid = std::process::id();
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".tmp.{pid}"));
    let tmp_path = PathBuf::from(tmp);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut file = opts.open(&tmp_path)?;
        file.write_all(data)?;
        file.flush()?;
        fs::rename(&tmp_path, path)
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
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
