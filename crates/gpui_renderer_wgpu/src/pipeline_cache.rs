//! Disk-backed wgpu pipeline cache with envelope checksum, safe single-open read,
//! error-scoped validation, and atomic write-and-rename persistence.
use parking_lot::Mutex;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

const MAX_CACHE_BYTES: u64 = 16 * 1024 * 1024;
const ENVELOPE_MAGIC: &[u8; 8] = b"GPUIPC02";
/// Magic, then a checksum of everything after it, then the pipeline variants the payload holds.
const ENVELOPE_HEADER_BYTES: usize = 20;
const ENVELOPE_VARIANTS_AT: usize = 16;
const MAX_ENVELOPE_BYTES: u64 = MAX_CACHE_BYTES + ENVELOPE_HEADER_BYTES as u64;
const CACHE_SUBDIR: &str = "gpui-wgpu";
/// Changes with `ENVELOPE_MAGIC`, so builds of either format never discard each other's file.
const FILE_PREFIX: &str = "pipeline-v2-";
/// Caches kept per GPU, so builds with different shaders used side by side all start warm.
const CACHES_PER_GPU: usize = 4;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) struct DiskPipelineCache {
    cache: wgpu::PipelineCache,
    path: Option<PathBuf>,
    /// Checksum of the envelope on disk, as last loaded or saved.
    saved_checksum: Mutex<Option<u64>>,
    variants: BuiltVariants,
    saving: AtomicBool,
}

/// Which pipeline variants the driver cache holds, and whether the file on disk lacks one of them.
#[derive(Debug, Default)]
struct BuiltVariants {
    held: AtomicU32,
    unsaved: AtomicBool,
}

impl BuiltVariants {
    fn loaded(held: u32) -> Self {
        Self {
            held: AtomicU32::new(held),
            unsaved: AtomicBool::new(false),
        }
    }

    fn holds(&self, variant: PipelineVariant) -> bool {
        variant
            .bit()
            .is_some_and(|bit| self.held.load(Ordering::Acquire) & bit != 0)
    }

    fn record(&self, variant: PipelineVariant) {
        if !self.holds(variant) {
            self.held
                .fetch_or(variant.bit().unwrap_or(0), Ordering::AcqRel);
            self.unsaved.store(true, Ordering::Release);
        }
    }
}

/// A group of pipelines that is always compiled together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PipelineVariant {
    pub(crate) target_format: wgpu::TextureFormat,
    pub(crate) depth_prepass: bool,
    pub(crate) kind: PipelineKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PipelineKind {
    /// The pipelines every renderer builds, which blend by alpha mode.
    Base { premultiplied_alpha: bool },
    /// Subpixel text, which is built when a scene first draws it.
    Subpixel,
    /// Backdrop blurs, which are built when a scene first draws one.
    BackdropBlur,
}

impl PipelineVariant {
    pub(crate) fn base(
        target_format: wgpu::TextureFormat,
        alpha_mode: wgpu::CompositeAlphaMode,
        depth_prepass: bool,
    ) -> Self {
        Self {
            target_format,
            depth_prepass,
            kind: PipelineKind::Base {
                premultiplied_alpha: alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied,
            },
        }
    }

    /// The envelope bit of this variant; `None` for a rare format, whose pipelines always count as new.
    fn bit(self) -> Option<u32> {
        let format = match self.target_format {
            wgpu::TextureFormat::Bgra8Unorm => 0,
            wgpu::TextureFormat::Rgba8Unorm => 1,
            _ => return None,
        };
        let kind = match self.kind {
            PipelineKind::Base {
                premultiplied_alpha: false,
            } => 0,
            PipelineKind::Base {
                premultiplied_alpha: true,
            } => 1,
            PipelineKind::Subpixel => 2,
            PipelineKind::BackdropBlur => 3,
        };
        Some(1 << (kind * 4 + format * 2 + u32::from(self.depth_prepass)))
    }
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
        Some(Self::load_from(
            device,
            cache_path(adapter_info, shader_source),
        ))
    }

    fn load_from(device: &wgpu::Device, path: Option<PathBuf>) -> Arc<Self> {
        let decoded = path.as_deref().and_then(|p| match read_bounded_regular(p) {
            ReadOutcome::Missing => None,
            ReadOutcome::Bytes(raw) => match decode_envelope(&raw) {
                Some(envelope) => Some((
                    envelope.checksum,
                    envelope.variants,
                    envelope.payload.to_vec(),
                )),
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

        let (cache, saved_checksum, held) = if let Some((checksum, held, payload)) = decoded {
            let validation_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            // SAFETY: `payload` was read from a private regular file owned by the current user
            // after verifying our magic and checksum envelope, and `create_pipeline_cache` is
            // guarded by validation/OOM error scopes so any rejected cache is unlinked and
            // replaced with an empty cache before any pipeline uses it.
            let candidate = unsafe {
                device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                    label: Some("gpui_pipeline_cache"),
                    data: Some(&payload),
                    // A blob from another driver build is refused here instead of silently emptied.
                    fallback: false,
                })
            };
            let oom_err = gpui::block_on(oom_scope.pop());
            let val_err = gpui::block_on(validation_scope.pop());
            if let Some(err) = val_err.or(oom_err) {
                log::warn!("Discarding rejected GPU pipeline cache: {err}");
                if let Some(p) = path.as_deref() {
                    let _ = fs::remove_file(p);
                }
                (create_empty_cache(device), None, 0)
            } else {
                (candidate, Some(checksum), held)
            }
        } else {
            (create_empty_cache(device), None, 0)
        };

        Arc::new(Self {
            cache,
            path,
            saved_checksum: Mutex::new(saved_checksum),
            variants: BuiltVariants::loaded(held),
            saving: AtomicBool::new(false),
        })
    }

    pub(crate) fn raw(&self) -> &wgpu::PipelineCache {
        &self.cache
    }

    /// Whether building `variant` only reads back pipelines the driver has compiled already.
    pub(crate) fn holds(&self, variant: PipelineVariant) -> bool {
        self.variants.holds(variant)
    }

    /// Notes that `variant` was built through this cache, so a new one is saved after the next present.
    pub(crate) fn record(&self, variant: PipelineVariant) {
        self.variants.record(variant);
    }

    /// Persists the cache off-thread via atomic temp-file + rename when a pipeline was compiled that the file
    /// lacks. Reading the blob back takes milliseconds of driver time, so a launch that hit the cache never does.
    pub(crate) fn save_if_grown_async(self: &Arc<Self>) {
        if !self.variants.unsaved.load(Ordering::Acquire) {
            return;
        }
        let Some(path) = self.path.clone() else {
            self.variants.unsaved.store(false, Ordering::Release);
            return;
        };
        if self.saving.swap(true, Ordering::AcqRel) {
            return;
        }
        // Cleared before the blob is read, so a pipeline built during the save asks for another one.
        self.variants.unsaved.store(false, Ordering::Release);
        let held = self.variants.held.load(Ordering::Acquire);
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
                let (checksum, envelope) = encode_envelope(held, &data);
                if *this.saved_checksum.lock() == Some(checksum) {
                    return;
                }
                if write_atomic(&path, &envelope).is_ok() {
                    *this.saved_checksum.lock() = Some(checksum);
                    remove_oldest_siblings(&path);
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
    Some(dir.join(cache_file_name(info.vendor, info.device, digest)))
}

fn cache_file_name(vendor: u32, device: u32, digest: u64) -> String {
    format!("{FILE_PREFIX}{vendor:04x}-{device:04x}-{digest:016x}.bin")
}

/// Keeps `current` and the newest other caches of the same GPU; other GPUs and temp files stay.
fn remove_oldest_siblings(current: &Path) {
    let (Some(dir), Some(name)) = (
        current.parent(),
        current.file_name().and_then(|n| n.to_str()),
    ) else {
        return;
    };
    let Some((device_prefix, _)) = split_cache_file_name(name) else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut siblings: Vec<_> = entries
        .flatten()
        .filter(|entry| {
            entry.file_name().to_str().is_some_and(|sibling| {
                sibling != name
                    && split_cache_file_name(sibling)
                        .is_some_and(|(prefix, _)| prefix == device_prefix)
            })
        })
        // The entry's own type, so a symlink or a directory is never followed or removed.
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| {
            let modified = entry.metadata().and_then(|meta| meta.modified()).ok();
            (modified, entry.path())
        })
        .collect();
    // Newest first; a file whose time cannot be read counts as the oldest.
    siblings.sort_unstable_by(|a, b| b.cmp(a));
    for (_, path) in siblings.iter().skip(CACHES_PER_GPU - 1) {
        let _ = fs::remove_file(path);
    }
}

/// Splits `pipeline-v2-8086-7d55-0123456789abcdef.bin` into `pipeline-v2-8086-7d55` and its digest.
fn split_cache_file_name(name: &str) -> Option<(&str, &str)> {
    let (prefix, digest) = name.strip_suffix(".bin")?.rsplit_once('-')?;
    (prefix.starts_with(FILE_PREFIX)
        && digest.len() == 16
        && digest.bytes().all(|b| b.is_ascii_hexdigit()))
    .then_some((prefix, digest))
}

#[derive(Debug, PartialEq, Eq)]
struct Envelope<'a> {
    checksum: u64,
    variants: u32,
    payload: &'a [u8],
}

/// Returns the envelope's checksum along with its bytes.
fn encode_envelope(variants: u32, payload: &[u8]) -> (u64, Vec<u8>) {
    let mut out = Vec::with_capacity(ENVELOPE_HEADER_BYTES + payload.len());
    out.extend_from_slice(ENVELOPE_MAGIC);
    out.extend_from_slice(&[0; 8]);
    out.extend_from_slice(&variants.to_le_bytes());
    out.extend_from_slice(payload);
    let checksum = fnv1a64(&out[ENVELOPE_VARIANTS_AT..]);
    out[ENVELOPE_MAGIC.len()..ENVELOPE_VARIANTS_AT].copy_from_slice(&checksum.to_le_bytes());
    (checksum, out)
}

fn decode_envelope(raw: &[u8]) -> Option<Envelope<'_>> {
    if raw.len() <= ENVELOPE_HEADER_BYTES {
        return None;
    }
    if &raw[..ENVELOPE_MAGIC.len()] != ENVELOPE_MAGIC {
        return None;
    }
    let checksum = u64::from_le_bytes(raw[8..ENVELOPE_VARIANTS_AT].try_into().ok()?);
    let variants = u32::from_le_bytes(
        raw[ENVELOPE_VARIANTS_AT..ENVELOPE_HEADER_BYTES]
            .try_into()
            .ok()?,
    );
    let payload = &raw[ENVELOPE_HEADER_BYTES..];
    if payload.len() as u64 > MAX_CACHE_BYTES {
        return None;
    }
    (fnv1a64(&raw[ENVELOPE_VARIANTS_AT..]) == checksum).then_some(Envelope {
        checksum,
        variants,
        payload,
    })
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
        let (checksum, mut encoded) = encode_envelope(0b101, payload);
        assert_eq!(
            decode_envelope(&encoded),
            Some(Envelope {
                checksum,
                variants: 0b101,
                payload,
            })
        );

        // Flip a variant bit -> rejected, or the file would claim pipelines it does not hold.
        let mut bad_variants = encoded.clone();
        bad_variants[ENVELOPE_VARIANTS_AT] ^= 0x02;
        assert_eq!(decode_envelope(&bad_variants), None);

        // Flip a payload byte -> rejected.
        let mut bad_payload = encoded.clone();
        bad_payload[ENVELOPE_HEADER_BYTES + 3] ^= 0x01;
        assert_eq!(decode_envelope(&bad_payload), None);

        // Corrupt magic -> rejected.
        encoded[0] = b'X';
        assert_eq!(decode_envelope(&encoded), None);

        // Truncated or empty payload -> rejected.
        assert_eq!(decode_envelope(b"GPUIPC02"), None);
        assert_eq!(decode_envelope(&encode_envelope(1, b"").1), None);
    }

    #[test]
    fn only_a_variant_the_loaded_blob_lacks_asks_for_a_save() {
        let base = PipelineVariant::base(
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::CompositeAlphaMode::PreMultiplied,
            false,
        );
        let subpixel = PipelineVariant {
            kind: PipelineKind::Subpixel,
            ..base
        };
        let unsaved = |variants: &BuiltVariants| variants.unsaved.load(Ordering::Acquire);

        let hit = BuiltVariants::loaded(base.bit().unwrap() | subpixel.bit().unwrap());
        hit.record(base);
        hit.record(subpixel);
        assert!(!unsaved(&hit), "a complete blob is never read back");

        let partial = BuiltVariants::loaded(base.bit().unwrap());
        partial.record(base);
        assert!(!unsaved(&partial));
        partial.record(subpixel);
        assert!(unsaved(&partial), "a lazily compiled pipeline is saved");
        assert!(partial.holds(subpixel));

        let rare = PipelineVariant {
            target_format: wgpu::TextureFormat::Rgba16Float,
            ..base
        };
        assert!(!BuiltVariants::loaded(u32::MAX).holds(rare));
    }

    /// The driver has to accept the blob it wrote itself, or every launch would compile from scratch.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_second_launch_hits_the_cache_the_first_one_saved() -> anyhow::Result<()> {
        use crate::wgpu_renderer::SharedPipelines;

        let (context, _) = crate::WgpuContext::new_headless(crate::HeadlessBackend::Auto)?;
        let device = &context.device;
        if !device.features().contains(wgpu::Features::PIPELINE_CACHE) {
            return Ok(());
        }
        let dir = std::env::temp_dir().join(format!(
            "gpui-pipeline-hit-test-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir)?;
        let path = dir.join(cache_file_name(1, 2, 3));
        let format = wgpu::TextureFormat::Bgra8Unorm;
        let alpha_mode = wgpu::CompositeAlphaMode::PreMultiplied;
        let base = PipelineVariant::base(format, alpha_mode, false);
        let launch = || {
            let cache = DiskPipelineCache::load_from(device, Some(path.clone()));
            let hit = cache.holds(base);
            SharedPipelines::new(Arc::clone(device), false, Some(Arc::clone(&cache))).prewarm();
            let saves = cache.variants.unsaved.load(Ordering::Acquire);
            cache.save_if_grown_async();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while cache.saving.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            (hit, saves)
        };

        let first = launch();
        let written = path.exists();
        let second = launch();
        let _ = fs::remove_file(&path);
        let _ = fs::remove_dir(&dir);
        assert_eq!(first, (false, true));
        assert!(written, "the first launch saved nothing");
        assert_eq!(second, (true, false));
        Ok(())
    }

    #[test]
    fn every_pipeline_variant_has_its_own_bit() {
        let mut seen = 0_u32;
        for target_format in [
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8Unorm,
        ] {
            for depth_prepass in [false, true] {
                for kind in [
                    PipelineKind::Base {
                        premultiplied_alpha: false,
                    },
                    PipelineKind::Base {
                        premultiplied_alpha: true,
                    },
                    PipelineKind::Subpixel,
                    PipelineKind::BackdropBlur,
                ] {
                    let variant = PipelineVariant {
                        target_format,
                        depth_prepass,
                        kind,
                    };
                    let bit = variant.bit().unwrap();
                    assert_eq!(seen & bit, 0, "{variant:?} shares a bit");
                    seen |= bit;
                }
            }
        }
    }

    #[test]
    fn a_saved_cache_keeps_the_four_newest_caches_of_its_gpu_and_touches_nothing_else() {
        use std::time::{Duration, SystemTime};

        let dir = std::env::temp_dir().join(format!(
            "gpui-pipeline-stale-test-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let write = |name: &str, age_minutes: u64| {
            let file = fs::File::create(dir.join(name)).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age_minutes * 60))
                .unwrap();
        };
        // The digests run against the ages, so an order by name keeps the wrong files.
        let sibling = |digest| cache_file_name(0x8086, 0x7d55, digest);
        let newest = [(0x10, 1), (0x0f, 2), (0x0e, 3)].map(|(digest, age)| (sibling(digest), age));
        let stale = [(0xf0, 4), (0xf1, 5)].map(|(digest, age)| (sibling(digest), age));
        // Just written, yet the oldest by its time: a clock that stepped back must not cost it.
        let current = sibling(0x01);
        let unrelated = [
            cache_file_name(0x8086, 0x7d56, 1),
            cache_file_name(0x1002, 0x7d55, 1),
            format!("{}.tmp.1.1", stale[0].0),
            "pipeline-v1-8086-7d55-0123456789abcdef.bin".to_owned(),
            "pipeline-v2-8086-7d55-notes.bin".to_owned(),
            "pipeline-v2-8086-7d55.bin".to_owned(),
        ];
        for (name, age) in newest.iter().chain(&stale) {
            write(name, *age);
        }
        for name in unrelated.iter().chain([&current]) {
            write(name, 60);
        }
        let directory = sibling(0xd0);
        fs::create_dir(dir.join(&directory)).unwrap();
        #[cfg(unix)]
        let link = sibling(0xe0);
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join(&current), dir.join(&link)).unwrap();

        remove_oldest_siblings(&dir.join(&current));

        for (name, _) in &stale {
            assert!(!dir.join(name).exists(), "{name} is past the newest four");
        }
        let kept: Vec<_> = newest
            .iter()
            .map(|(name, _)| name)
            .chain(&unrelated)
            .chain([&current])
            .collect();
        for name in kept.iter().copied().chain([&directory]) {
            assert!(dir.join(name).exists(), "{name} was removed");
        }
        #[cfg(unix)]
        {
            assert!(
                dir.join(&link).is_symlink(),
                "a symlink is no cache of ours"
            );
            let _ = fs::remove_file(dir.join(&link));
        }

        for name in kept {
            let _ = fs::remove_file(dir.join(name));
        }
        let _ = fs::remove_dir(dir.join(&directory));
        let _ = fs::remove_dir(&dir);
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
        let (_, payload) = encode_envelope(1, b"hello-pipelines");
        write_atomic(&target, &payload).unwrap();
        match read_bounded_regular(&target) {
            ReadOutcome::Bytes(raw) => {
                assert_eq!(
                    decode_envelope(&raw).map(|envelope| envelope.payload),
                    Some(&b"hello-pipelines"[..])
                )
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
