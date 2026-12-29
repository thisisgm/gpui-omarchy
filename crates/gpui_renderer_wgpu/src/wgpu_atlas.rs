use anyhow::{Context as _, Result};
use etagere::{AtlasAllocator, size2};
use gpui::{
    AtlasBackend, AtlasInvalidationFlag, AtlasKey, AtlasState, AtlasTextureId, AtlasTextureKind,
    AtlasTextureList, AtlasTile, Bounds, DevicePixels, PlatformAtlas, Point, Size, TileId,
};
use gpui_util::collections::FxHashMap;
use parking_lot::Mutex;
use std::cell::RefCell;
use std::{borrow::Cow, ops, sync::Arc};
#[cfg(not(target_family = "wasm"))]
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use crate::{WgpuContext, damage::UploadedAreas};

const DEFAULT_ATLAS_SIZE: Size<DevicePixels> = Size {
    width: DevicePixels(1024),
    height: DevicePixels(1024),
};

const DEDICATED_TEXTURE_THRESHOLD: i32 = 512;

/// Uploads above the 4 MiB host block (up to max_buffer_size) use a one-shot buffer, else fall back to write_texture.
const DIRECT_UPLOAD_THRESHOLD: u64 = 4 * 1024 * 1024;
const MAX_PACKED_TILES_PER_TEXTURE: u32 = 16_384;

fn is_dedicated_size(size: Size<DevicePixels>) -> bool {
    size.width.0 > DEDICATED_TEXTURE_THRESHOLD || size.height.0 > DEDICATED_TEXTURE_THRESHOLD
}

fn device_size_to_etagere(size: Size<DevicePixels>) -> etagere::Size {
    size2(size.width.0, size.height.0)
}

fn etagere_point_to_device(point: etagere::Point) -> Point<DevicePixels> {
    Point {
        x: DevicePixels(point.x),
        y: DevicePixels(point.y),
    }
}

#[cfg(not(target_family = "wasm"))]
#[derive(Default)]
struct ReclaimPollState {
    running: bool,
    pending: Option<Arc<AtomicBool>>,
    stopped: bool,
}

pub struct WgpuAtlas {
    state: RefCell<AtlasState<WgpuAtlasTextures>>,
    glyphs_invalidated: AtlasInvalidationFlag,
}

#[cfg(not(target_family = "wasm"))]
impl Drop for WgpuAtlas {
    fn drop(&mut self) {
        self.state.get_mut().backend.reclaim_poll.lock().stopped = true;
    }
}

struct PendingUpload {
    bounds: Bounds<DevicePixels>,
    data: Vec<u8>,
}

struct WgpuAtlasTextures {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    max_texture_size: u32,
    color_texture_format: wgpu::TextureFormat,
    storage: WgpuAtlasStorage,
    pending_uploads: FxHashMap<(AtlasTextureId, u32), PendingUpload>,
    next_texture_generation: u64,
    dropped_textures: bool,
    dropped_texture_count: u64,
    #[cfg(not(target_family = "wasm"))]
    reclaim_poll: Arc<Mutex<ReclaimPollState>>,
}

pub struct WgpuTextureInfo {
    pub view: wgpu::TextureView,
    /// Distinguishes new textures that reuse an [`AtlasTextureId`].
    pub generation: u64,
}

impl WgpuAtlas {
    pub fn new(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        color_texture_format: wgpu::TextureFormat,
    ) -> Self {
        let max_texture_size = device.limits().max_texture_dimension_2d;
        let state = AtlasState::new(WgpuAtlasTextures {
            device,
            queue,
            max_texture_size,
            color_texture_format,
            storage: WgpuAtlasStorage::default(),
            pending_uploads: FxHashMap::default(),
            next_texture_generation: 0,
            dropped_textures: false,
            dropped_texture_count: 0,
            #[cfg(not(target_family = "wasm"))]
            reclaim_poll: Arc::new(Mutex::new(ReclaimPollState::default())),
        });
        let glyphs_invalidated = state.glyphs_invalidated_flag();
        WgpuAtlas {
            state: RefCell::new(state),
            glyphs_invalidated,
        }
    }

    pub fn from_context(context: &WgpuContext) -> Self {
        Self::new(
            context.device.clone(),
            context.queue.clone(),
            context.color_texture_format(),
        )
    }

    /// Flushes pending uploads; copies above the direct threshold record into `encoder` before the frame draws.
    pub fn before_frame(&self, encoder: &mut wgpu::CommandEncoder) {
        self.state.borrow_mut().backend.flush_uploads(encoder);
    }

    /// Tells what became of tiles that a frame may still draw. Returns a different value than
    /// before if any glyph or texture is gone. If `wanted` returns true for that value, sets
    /// `uploads` to what the next [`Self::before_frame`] writes, and otherwise empties it.
    pub(crate) fn pending_changes(
        &self,
        uploads: &mut UploadedAreas,
        wanted: impl FnOnce((u64, u64)) -> bool,
    ) -> (u64, u64) {
        let state = self.state.borrow();
        let removals = (state.generation(), state.backend.dropped_texture_count);
        uploads.clear();
        if wanted(removals) {
            for ((texture, _), upload) in &state.backend.pending_uploads {
                uploads.add(*texture, upload.bounds);
            }
        }
        removals
    }

    pub fn take_dropped_textures(&self) -> bool {
        std::mem::take(&mut self.state.borrow_mut().backend.dropped_textures)
    }

    #[cfg(not(target_family = "wasm"))]
    pub fn schedule_reclaim_poll(&self) {
        let (device, queue, reclaim_poll) = {
            let lock = self.state.borrow();
            (
                Arc::clone(&lock.backend.device),
                Arc::clone(&lock.backend.queue),
                Arc::clone(&lock.backend.reclaim_poll),
            )
        };
        Self::schedule_reclaim_poll_with(device, queue, reclaim_poll);
    }

    #[cfg(not(target_family = "wasm"))]
    fn schedule_reclaim_poll_with(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        reclaim_poll: Arc<Mutex<ReclaimPollState>>,
    ) {
        let done = Arc::new(AtomicBool::new(false));
        queue.on_submitted_work_done({
            let done = Arc::clone(&done);
            move || {
                done.store(true, Ordering::Release);
            }
        });

        let mut state = reclaim_poll.lock();
        if state.stopped {
            return;
        }
        state.pending = Some(done);
        if state.running {
            return;
        }
        state.running = true;
        drop(state);

        if let Err(error) = std::thread::Builder::new()
            .name("wgpu-atlas-reclaim".to_owned())
            .spawn({
                let reclaim_poll = Arc::clone(&reclaim_poll);
                move || {
                    loop {
                        let mut target_done = {
                            let mut state = reclaim_poll.lock();
                            if state.stopped {
                                state.running = false;
                                break;
                            }
                            let Some(done) = state.pending.take() else {
                                state.running = false;
                                break;
                            };
                            done
                        };
                        let mut delay_ms = 16u64;
                        loop {
                            if target_done.load(Ordering::Acquire) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(delay_ms));
                            {
                                let mut state = reclaim_poll.lock();
                                if state.stopped {
                                    state.running = false;
                                    return;
                                }
                            }
                            match device.poll(wgpu::PollType::Poll) {
                                Ok(wgpu::PollStatus::QueueEmpty) => break,
                                Ok(_) => {
                                    if target_done.load(Ordering::Acquire) {
                                        break;
                                    }
                                    let mut state = reclaim_poll.lock();
                                    if state.stopped {
                                        state.running = false;
                                        return;
                                    }
                                    if let Some(newer_done) = state.pending.take() {
                                        target_done = newer_done;
                                        delay_ms = 16;
                                    } else {
                                        delay_ms = (delay_ms * 2).min(250);
                                    }
                                }
                                Err(error) => {
                                    log::debug!("wgpu atlas reclaim poll stopped: {error}");
                                    reclaim_poll.lock().running = false;
                                    return;
                                }
                            }
                        }
                    }
                }
            })
        {
            log::warn!("failed to spawn wgpu atlas reclaim thread: {error}");
            reclaim_poll.lock().running = false;
        }
    }

    /// The memory of every texture that holds a tile.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn occupied_bytes(&self) -> usize {
        let state = self.state.borrow();
        let storage = &state.backend.storage;
        [
            &storage.monochrome_textures,
            &storage.subpixel_textures,
            &storage.polychrome_textures,
        ]
        .into_iter()
        .flat_map(|list| list.textures.iter().flatten())
        .map(|texture| texture.byte_size)
        .sum()
    }

    /// Runs `remove`, and frees the textures it dropped once the GPU is done with them.
    fn remove_and_reclaim<R>(
        &self,
        remove: impl FnOnce(&mut AtlasState<WgpuAtlasTextures>) -> R,
    ) -> R {
        let mut state = self.state.borrow_mut();
        #[cfg(not(target_family = "wasm"))]
        let dropped_before = state.backend.dropped_texture_count;
        let result = remove(&mut state);
        #[cfg(not(target_family = "wasm"))]
        if state.backend.dropped_texture_count != dropped_before {
            let device = Arc::clone(&state.backend.device);
            drop(state);
            match device.poll(wgpu::PollType::Poll) {
                Ok(wgpu::PollStatus::QueueEmpty) => {}
                Ok(_) => self.schedule_reclaim_poll(),
                Err(error) => log::debug!("wgpu atlas reclaim poll skipped: {error}"),
            }
        }
        result
    }

    /// Returns the view backing `id`, or `None` once every tile in it has been
    /// removed. A scene can still reference such a texture when a cached view
    /// replays a paint from before the image was dropped, so callers must skip
    /// those sprites rather than assume the texture exists.
    pub fn get_texture_info(&self, id: AtlasTextureId) -> Option<WgpuTextureInfo> {
        let lock = self.state.borrow();
        let texture = lock.backend.storage.get(id)?;
        Some(WgpuTextureInfo {
            view: texture.view.clone(),
            generation: texture.generation,
        })
    }

    /// Clears all cached textures and tiles, forcing them to be recreated.
    /// Use this for incremental recovery when the device is still valid.
    pub fn clear(&self) {
        self.state.borrow_mut().clear(|textures| {
            textures.dropped_textures |= textures.storage.has_live_textures();
            textures.storage = WgpuAtlasStorage::default();
            textures.pending_uploads.clear();
        });
    }

    /// Handles device lost by clearing all textures and cached tiles.
    /// The atlas will lazily recreate textures as needed on subsequent frames.
    pub fn handle_device_lost(&self, context: &WgpuContext) {
        self.state.borrow_mut().clear(|textures| {
            textures.device = context.device.clone();
            textures.queue = context.queue.clone();
            textures.max_texture_size = textures.device.limits().max_texture_dimension_2d;
            textures.color_texture_format = context.color_texture_format();
            textures.storage = WgpuAtlasStorage::default();
            textures.pending_uploads.clear();
            textures.dropped_textures = false;
            #[cfg(not(target_family = "wasm"))]
            {
                textures.reclaim_poll.lock().stopped = true;
                textures.reclaim_poll = Arc::new(Mutex::new(ReclaimPollState::default()));
            }
        });
    }
}

impl PlatformAtlas for WgpuAtlas {
    fn max_texture_dimension(&self) -> DevicePixels {
        DevicePixels(self.state.borrow().backend.max_texture_size as i32)
    }

    fn get_or_insert_with<'a>(
        &self,
        key: AtlasKey,
        build: &mut dyn FnMut() -> Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>,
    ) -> Result<Option<AtlasTile>> {
        self.state.borrow_mut().get_or_insert_with(key, build)
    }

    fn get_or_insert_svg_with<'a>(
        &self,
        key: AtlasKey,
        build: &mut dyn FnMut() -> Result<Option<gpui::SvgAtlasRaster<'a>>>,
    ) -> Result<Option<gpui::SvgAtlasTile>> {
        self.state.borrow_mut().get_or_insert_svg_with(key, build)
    }

    fn remove(&self, key: &AtlasKey) {
        self.remove_and_reclaim(|state| state.remove(key));
    }

    fn remove_where(&self, predicate: &mut dyn FnMut(&AtlasKey) -> bool) {
        self.remove_and_reclaim(|state| state.remove_where(predicate));
    }

    fn mark_used(&self, draw_id: u64, tiles: &mut dyn Iterator<Item = AtlasTile>) {
        self.state.borrow_mut().mark_used(draw_id, tiles);
    }

    fn evict_unused(&self, oldest_kept: u64) -> usize {
        self.remove_and_reclaim(|state| state.evict_unused(oldest_kept))
    }

    fn texture_bytes(&self, texture_id: AtlasTextureId) -> usize {
        self.state.borrow().texture_bytes(texture_id)
    }

    fn take_glyphs_invalidated(&self) -> bool {
        self.glyphs_invalidated.take()
    }

    fn generation(&self) -> Option<u64> {
        Some(self.state.borrow().generation())
    }

    fn snapshot_generation(&self) -> Option<u64> {
        Some(self.state.borrow().snapshot_generation())
    }
}

impl AtlasBackend for WgpuAtlasTextures {
    fn insert(
        &mut self,
        kind: AtlasTextureKind,
        is_image: bool,
        size: Size<DevicePixels>,
        bytes: &[u8],
    ) -> Result<AtlasTile> {
        let tile = self
            .allocate(size, kind, is_image)
            .context("failed to allocate")?;
        self.upload_texture(tile.texture_id, tile.tile_id, tile.bounds, bytes);
        Ok(tile)
    }

    fn remove(&mut self, tile: AtlasTile) {
        let id = tile.texture_id;
        let Some(texture_slot) = self.storage[id.kind].textures.get_mut(id.index as usize) else {
            return;
        };

        if let Some(mut texture) = texture_slot.take() {
            self.pending_uploads.remove(&(id, tile.tile_id.0));
            texture.allocator.deallocate(tile.tile_id.into());
            texture.decrement_ref_count();
            if texture.is_unreferenced() {
                // Frees the memory once submitted frames finish, even while a cached bind group holds it.
                texture.texture.destroy();
                self.dropped_textures = true;
                self.dropped_texture_count = self.dropped_texture_count.wrapping_add(1);
                self.storage[id.kind]
                    .free_list
                    .push(texture.id.index as usize);
            } else {
                *texture_slot = Some(texture);
            }
        }
    }

    fn texture_bytes(&self, texture_id: AtlasTextureId) -> usize {
        self.storage
            .get(texture_id)
            .map_or(0, |texture| texture.byte_size)
    }
}

impl WgpuAtlasTextures {
    fn allocate(
        &mut self,
        size: Size<DevicePixels>,
        texture_kind: AtlasTextureKind,
        is_image: bool,
    ) -> Option<AtlasTile> {
        let max_texture_size = self.max_texture_size as i32;
        if size.width.0 <= 0
            || size.height.0 <= 0
            || size.width.0 > max_texture_size
            || size.height.0 > max_texture_size
        {
            return None;
        }
        let dedicated = is_dedicated_size(size);
        if !dedicated {
            let textures = &mut self.storage[texture_kind];

            if let Some(tile) = textures
                .iter_mut()
                .rev()
                .filter(|texture| !texture.dedicated && texture.is_image == is_image)
                .find_map(|texture| texture.allocate(size))
            {
                return Some(tile);
            }
        }

        let texture = self.push_texture(size, texture_kind, dedicated, is_image);
        texture.allocate(size)
    }

    fn push_texture(
        &mut self,
        min_size: Size<DevicePixels>,
        kind: AtlasTextureKind,
        dedicated: bool,
        is_image: bool,
    ) -> &mut WgpuAtlasTexture {
        let max_texture_size = self.max_texture_size as i32;
        let max_atlas_size = Size {
            width: DevicePixels(max_texture_size),
            height: DevicePixels(max_texture_size),
        };

        let size = if dedicated {
            min_size.min(&max_atlas_size)
        } else {
            DEFAULT_ATLAS_SIZE.min(&max_atlas_size)
        };
        let format = match kind {
            AtlasTextureKind::Monochrome => wgpu::TextureFormat::R8Unorm,
            AtlasTextureKind::Subpixel | AtlasTextureKind::Polychrome => self.color_texture_format,
        };
        let bytes_per_pixel = match format {
            wgpu::TextureFormat::R8Unorm => 1usize,
            _ => 4usize,
        };
        let byte_size = (size.width.0 as usize)
            .saturating_mul(size.height.0 as usize)
            .saturating_mul(bytes_per_pixel);

        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("atlas"),
            size: wgpu::Extent3d {
                width: size.width.0 as u32,
                height: size.height.0 as u32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        let texture_list = &mut self.storage[kind];
        let index = texture_list.free_list.pop();
        let generation = self.next_texture_generation;
        self.next_texture_generation = self.next_texture_generation.wrapping_add(1);

        let atlas_texture = WgpuAtlasTexture {
            id: AtlasTextureId {
                index: index.unwrap_or(texture_list.textures.len()) as u32,
                kind,
            },
            generation,
            dedicated,
            is_image,
            byte_size,
            allocator: AtlasAllocator::new(device_size_to_etagere(size)),
            format,
            texture,
            view,
            live_atlas_keys: 0,
        };

        if let Some(ix) = index {
            texture_list.textures[ix] = Some(atlas_texture);
            texture_list
                .textures
                .get_mut(ix)
                .and_then(|t| t.as_mut())
                .expect("texture must exist")
        } else {
            texture_list.textures.push(Some(atlas_texture));
            texture_list
                .textures
                .last_mut()
                .and_then(|t| t.as_mut())
                .expect("texture must exist")
        }
    }

    fn upload_texture(
        &mut self,
        id: AtlasTextureId,
        tile_id: TileId,
        bounds: Bounds<DevicePixels>,
        bytes: &[u8],
    ) {
        let data = self
            .storage
            .get(id)
            .map(|texture| swizzle_upload_data(bytes, texture.format).into_owned())
            .unwrap_or_else(|| bytes.to_vec());

        self.pending_uploads
            .insert((id, tile_id.0), PendingUpload { bounds, data });
    }

    fn flush_uploads(&mut self, encoder: &mut wgpu::CommandEncoder) {
        for ((id, _), upload) in self.pending_uploads.drain() {
            let Some(texture) = self.storage.get(id) else {
                continue;
            };
            let bytes_per_row =
                upload.bounds.size.width.0 as u32 * texture.bytes_per_pixel() as u32;
            let destination = wgpu::TexelCopyTextureInfo {
                texture: &texture.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: upload.bounds.origin.x.0 as u32,
                    y: upload.bounds.origin.y.0 as u32,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            };
            let extent = wgpu::Extent3d {
                width: upload.bounds.size.width.0 as u32,
                height: upload.bounds.size.height.0 as u32,
                depth_or_array_layers: 1,
            };
            if Self::copy_through_own_buffer(
                &self.device,
                encoder,
                &upload.data,
                bytes_per_row,
                destination,
                extent,
            ) {
                // Like a dropped texture, the buffer's memory is reclaimed once the frame completes.
                self.dropped_textures = true;
                continue;
            }
            self.queue.write_texture(
                destination,
                &upload.data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: None,
                },
                extent,
            );
        }
    }

    /// Stages uploads above `DIRECT_UPLOAD_THRESHOLD` (up to `max_buffer_size`) into `encoder`, returning false to fall back.
    #[cold]
    #[inline(never)]
    fn copy_through_own_buffer(
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        data: &[u8],
        bytes_per_row: u32,
        destination: wgpu::TexelCopyTextureInfo<'_>,
        extent: wgpu::Extent3d,
    ) -> bool {
        let padded_bytes_per_row =
            bytes_per_row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let size = u64::from(padded_bytes_per_row) * u64::from(extent.height);
        if size <= DIRECT_UPLOAD_THRESHOLD || size > device.limits().max_buffer_size {
            return false;
        }
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("atlas_upload"),
            size,
            usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        });
        {
            let Ok(mut mapped) = buffer.get_mapped_range_mut(..) else {
                return false;
            };
            for (row, source) in data
                .chunks_exact(bytes_per_row as usize)
                .take(extent.height as usize)
                .enumerate()
            {
                let start = row * padded_bytes_per_row as usize;
                mapped
                    .slice(start..start + source.len())
                    .copy_from_slice(source);
            }
        }
        buffer.unmap();
        encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: None,
                },
            },
            destination,
            extent,
        );
        true
    }
}

#[derive(Default)]
struct WgpuAtlasStorage {
    monochrome_textures: AtlasTextureList<WgpuAtlasTexture>,
    subpixel_textures: AtlasTextureList<WgpuAtlasTexture>,
    polychrome_textures: AtlasTextureList<WgpuAtlasTexture>,
}

impl ops::Index<AtlasTextureKind> for WgpuAtlasStorage {
    type Output = AtlasTextureList<WgpuAtlasTexture>;
    fn index(&self, kind: AtlasTextureKind) -> &Self::Output {
        match kind {
            AtlasTextureKind::Monochrome => &self.monochrome_textures,
            AtlasTextureKind::Subpixel => &self.subpixel_textures,
            AtlasTextureKind::Polychrome => &self.polychrome_textures,
        }
    }
}

impl ops::IndexMut<AtlasTextureKind> for WgpuAtlasStorage {
    fn index_mut(&mut self, kind: AtlasTextureKind) -> &mut Self::Output {
        match kind {
            AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
            AtlasTextureKind::Subpixel => &mut self.subpixel_textures,
            AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
        }
    }
}

impl WgpuAtlasStorage {
    fn get(&self, id: AtlasTextureId) -> Option<&WgpuAtlasTexture> {
        self[id.kind]
            .textures
            .get(id.index as usize)
            .and_then(|t| t.as_ref())
    }

    fn has_live_textures(&self) -> bool {
        self.monochrome_textures
            .textures
            .iter()
            .any(Option::is_some)
            || self.subpixel_textures.textures.iter().any(Option::is_some)
            || self
                .polychrome_textures
                .textures
                .iter()
                .any(Option::is_some)
    }
}

struct WgpuAtlasTexture {
    id: AtlasTextureId,
    generation: u64,
    dedicated: bool,
    is_image: bool,
    byte_size: usize,
    allocator: AtlasAllocator,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    format: wgpu::TextureFormat,
    live_atlas_keys: u32,
}

impl WgpuAtlasTexture {
    fn allocate(&mut self, size: Size<DevicePixels>) -> Option<AtlasTile> {
        if !self.dedicated && self.live_atlas_keys >= MAX_PACKED_TILES_PER_TEXTURE {
            return None;
        }
        let allocation = self.allocator.allocate(device_size_to_etagere(size))?;
        let tile = AtlasTile {
            texture_id: self.id,
            tile_id: allocation.id.into(),
            padding: 0,
            bounds: Bounds {
                origin: etagere_point_to_device(allocation.rectangle.min),
                size,
            },
        };
        self.live_atlas_keys += 1;
        Some(tile)
    }

    fn bytes_per_pixel(&self) -> u8 {
        match self.format {
            wgpu::TextureFormat::R8Unorm => 1,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm => 4,
            _ => 4,
        }
    }

    fn decrement_ref_count(&mut self) {
        self.live_atlas_keys -= 1;
    }

    fn is_unreferenced(&self) -> bool {
        self.live_atlas_keys == 0
    }
}

fn swizzle_upload_data<'a>(bytes: &'a [u8], format: wgpu::TextureFormat) -> Cow<'a, [u8]> {
    match format {
        wgpu::TextureFormat::Rgba8Unorm => {
            let mut data = bytes.to_vec();
            for pixel in data.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            Cow::Owned(data)
        }
        _ => Cow::Borrowed(bytes),
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use gpui::{ImageId, RenderImageParams};
    use std::sync::Arc;

    fn flush(atlas: &WgpuAtlas) {
        let (device, queue) = {
            let lock = atlas.state.borrow();
            (lock.backend.device.clone(), lock.backend.queue.clone())
        };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        atlas.before_frame(&mut encoder);
        queue.submit([encoder.finish()]);
    }

    /// Fails the test on drop if its thread raised a validation error. The device is shared, so its
    /// own error record also holds errors other tests raise on purpose; error scopes are per thread.
    struct ValidationCheck(Option<wgpu::ErrorScopeGuard>);

    impl Drop for ValidationCheck {
        fn drop(&mut self) {
            let error = self.0.take().and_then(|scope| gpui::block_on(scope.pop()));
            if !std::thread::panicking() {
                assert!(error.is_none(), "wgpu validation error: {error:?}");
            }
        }
    }

    fn test_device_and_queue()
    -> anyhow::Result<(Arc<wgpu::Device>, Arc<wgpu::Queue>, ValidationCheck)> {
        // Avoid racing Vulkan debug-object naming against other tests destroying instances.
        let (context, _) = WgpuContext::new_headless(crate::HeadlessBackend::Auto)?;
        let scope = context
            .device
            .push_error_scope(wgpu::ErrorFilter::Validation);
        Ok((context.device, context.queue, ValidationCheck(Some(scope))))
    }

    #[test]
    #[should_panic(expected = "wgpu validation error")]
    fn atlas_tests_fail_on_validation_errors() {
        let gpu = test_device_and_queue().unwrap();
        let _ = gpu.0.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 4,
            usage: wgpu::BufferUsages::empty(),
            mapped_at_creation: false,
        });
    }

    #[test]
    fn device_replacement_updates_texture_limit() -> anyhow::Result<()> {
        let context = |max_texture_dimension_2d| -> anyhow::Result<_> {
            let mut context = WgpuContext::new_noop()?;
            let (device, queue) =
                gpui::block_on(context.adapter.request_device(&wgpu::DeviceDescriptor {
                    required_limits: wgpu::Limits {
                        max_texture_dimension_2d,
                        ..wgpu::Limits::downlevel_defaults()
                    },
                    ..Default::default()
                }))?;
            context.device = Arc::new(device);
            context.queue = Arc::new(queue);
            Ok(context)
        };
        let small = context(1024)?;
        let large = context(2048)?;
        let atlas = WgpuAtlas::from_context(&small);
        let key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(1),
            frame_index: 0,
        });
        let size = Size {
            width: DevicePixels(1025),
            height: DevicePixels(1),
        };
        let insert = || {
            atlas.get_or_insert_with(key.clone(), &mut || {
                Ok(Some((size, Cow::Owned(vec![0; 1025 * 4]))))
            })
        };

        assert!(insert().is_err());
        atlas.handle_device_lost(&large);
        assert!(insert()?.is_some());
        atlas.handle_device_lost(&small);
        assert!(insert().is_err());
        Ok(())
    }

    #[test]
    fn before_frame_skips_uploads_for_removed_texture() -> anyhow::Result<()> {
        let (device, queue, _validation) = test_device_and_queue()?;

        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
        let key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(1),
            frame_index: 0,
        });
        let size = Size {
            width: DevicePixels(1),
            height: DevicePixels(1),
        };
        let mut build = || Ok(Some((size, Cow::Owned(vec![0, 0, 0, 255]))));

        // Regression test: before the fix, this panicked in flush_uploads
        atlas
            .get_or_insert_with(key.clone(), &mut build)?
            .expect("tile should be created");
        atlas.remove(&key);
        flush(&atlas);
        Ok(())
    }

    #[test]
    fn remove_deallocates_tile_space_for_reuse() -> anyhow::Result<()> {
        let (device, queue, _validation) = test_device_and_queue()?;
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);

        let small = Size {
            width: DevicePixels(64),
            height: DevicePixels(64),
        };
        let medium = Size {
            width: DevicePixels(500),
            height: DevicePixels(500),
        };

        let make_key = |image_id: usize| {
            AtlasKey::Image(RenderImageParams {
                image_id: ImageId(image_id),
                frame_index: 0,
            })
        };
        let insert = |key: AtlasKey, size: Size<DevicePixels>| {
            let byte_count = (size.width.0 as usize) * (size.height.0 as usize) * 4;
            atlas
                .get_or_insert_with(key, &mut || {
                    Ok(Some((size, Cow::Owned(vec![0u8; byte_count]))))
                })
                .expect("allocation should succeed")
                .expect("callback returns Some")
        };

        let keeper_key = make_key(1);
        let medium_key_a = make_key(2);
        let medium_key_b = make_key(3);
        let medium_key_c = make_key(4);

        let keeper_tile = insert(keeper_key, small);
        let tile_a = insert(medium_key_a.clone(), medium);
        let tile_b = insert(medium_key_b, medium);
        assert_eq!(keeper_tile.texture_id, tile_a.texture_id);
        assert_eq!(keeper_tile.texture_id, tile_b.texture_id);

        atlas.remove(&medium_key_a);
        let tile_c = insert(medium_key_c, medium);
        assert_eq!(tile_c.texture_id, keeper_tile.texture_id);
        Ok(())
    }

    #[test]
    fn reused_texture_id_has_new_generation() -> anyhow::Result<()> {
        let (device, queue, _validation) = test_device_and_queue()?;
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
        let size = Size {
            width: DevicePixels(700),
            height: DevicePixels(700),
        };
        let make_key = |image_id| {
            AtlasKey::Image(RenderImageParams {
                image_id: ImageId(image_id),
                frame_index: 0,
            })
        };
        let insert = |key: AtlasKey| {
            atlas
                .get_or_insert_with(key, &mut || {
                    Ok(Some((
                        size,
                        Cow::Owned(vec![0; size.width.0 as usize * size.height.0 as usize * 4]),
                    )))
                })
                .expect("allocation should succeed")
                .expect("callback returns Some")
        };

        let first_key = make_key(1);
        let first_tile = insert(first_key.clone());
        let first_generation = atlas
            .get_texture_info(first_tile.texture_id)
            .context("first texture should exist")?
            .generation;
        atlas.remove(&first_key);
        assert!(atlas.get_texture_info(first_tile.texture_id).is_none());

        let second_tile = insert(make_key(2));
        let second_generation = atlas
            .get_texture_info(second_tile.texture_id)
            .context("second texture should exist")?
            .generation;

        assert_eq!(second_tile.texture_id, first_tile.texture_id);
        assert_ne!(second_generation, first_generation);
        Ok(())
    }

    #[test]
    fn swizzle_upload_data_preserves_bgra_uploads() {
        let input = vec![0x10, 0x20, 0x30, 0x40];
        assert_eq!(
            swizzle_upload_data(&input, wgpu::TextureFormat::Bgra8Unorm).as_ref(),
            input.as_slice()
        );
    }

    #[test]
    fn swizzle_upload_data_converts_bgra_to_rgba() {
        let input = vec![0x10, 0x20, 0x30, 0x40, 0xAA, 0xBB, 0xCC, 0xDD];
        assert_eq!(
            swizzle_upload_data(&input, wgpu::TextureFormat::Rgba8Unorm).as_ref(),
            &[0x30, 0x20, 0x10, 0x40, 0xCC, 0xBB, 0xAA, 0xDD]
        );
    }

    fn glyph_key(glyph_id: u32, is_emoji: bool) -> AtlasKey {
        AtlasKey::Glyph(gpui::RenderGlyphParams {
            font_id: gpui::FontId(1),
            glyph_id: gpui::GlyphId(glyph_id),
            font_size: gpui::px(14.),
            subpixel_variant: Point::default(),
            scale_factor: 1.,
            is_emoji,
            subpixel_rendering: false,
            dilation: 0,
        })
    }

    fn insert_square(atlas: &WgpuAtlas, key: AtlasKey, bytes_per_pixel: usize) -> AtlasTile {
        let extent = Size {
            width: DevicePixels(16),
            height: DevicePixels(16),
        };
        atlas
            .get_or_insert_with(key, &mut || {
                Ok(Some((
                    extent,
                    Cow::Owned(vec![255; 16 * 16 * bytes_per_pixel]),
                )))
            })
            .expect("the atlas takes a 16 by 16 tile")
            .expect("the builder always returns a tile")
    }

    #[test]
    fn removing_a_glyph_tile_whose_region_goes_to_another_glyph_changes_the_generation()
    -> anyhow::Result<()> {
        let (device, queue, _validation) = test_device_and_queue()?;
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
        let old = insert_square(&atlas, glyph_key(1, false), 1);
        flush(&atlas);
        let before = atlas.generation();
        atlas.remove(&glyph_key(1, false));
        let new = insert_square(&atlas, glyph_key(2, false), 1);
        flush(&atlas);
        assert_eq!(
            old.texture_id, new.texture_id,
            "the removed texture was not reused"
        );
        assert_eq!(old.bounds, new.bounds, "the removed region was not reused");
        assert_ne!(
            atlas.generation(),
            before,
            "a run keeping the removed glyph would paint the glyph now in its region"
        );
        Ok(())
    }

    #[test]
    fn removing_an_image_tile_keeps_the_generation_and_every_glyph_region() -> anyhow::Result<()> {
        let (device, queue, _validation) = test_device_and_queue()?;
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
        let image = |id| {
            AtlasKey::Image(RenderImageParams {
                image_id: ImageId(id),
                frame_index: 0,
            })
        };
        let emoji = insert_square(&atlas, glyph_key(3, true), 4);
        let glyph = insert_square(&atlas, glyph_key(4, false), 1);
        let old: Vec<AtlasTile> = (1..=32)
            .map(|id| insert_square(&atlas, image(id), 4))
            .collect();
        flush(&atlas);
        assert!(
            old.iter().all(|tile| tile.texture_id != emoji.texture_id),
            "an image shares the emoji's texture"
        );
        let before = atlas.generation();
        for id in 1..=32 {
            atlas.remove(&image(id));
        }
        assert_eq!(
            atlas.generation(),
            before,
            "removing an image changed the generation"
        );
        let mut reused = 0;
        for id in 100..164 {
            let new = insert_square(&atlas, image(id), 4);
            reused += old
                .iter()
                .filter(|tile| (tile.texture_id, tile.bounds) == (new.texture_id, new.bounds))
                .count();
            assert!(
                new.texture_id != emoji.texture_id || !new.bounds.intersects(&emoji.bounds),
                "image {id} took part of the emoji's region"
            );
        }
        flush(&atlas);
        assert!(reused > 0, "no removed image region was handed out again");
        assert_eq!(insert_square(&atlas, glyph_key(3, true), 4), emoji);
        assert_eq!(insert_square(&atlas, glyph_key(4, false), 1), glyph);
        Ok(())
    }

    #[test]
    fn only_uploads_above_the_threshold_take_their_own_buffer() -> anyhow::Result<()> {
        let (device, queue, _validation) = test_device_and_queue()?;
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
        // 1024x1024 pads to exactly 4 MiB; 1100 px rows pad from 4,400 to 4,608 bytes.
        for (image_id, width, height, staged_directly) in [
            (1, 600, 400, false),
            (2, 1024, 1024, false),
            (3, 1100, 1000, true),
        ] {
            let size = Size {
                width: DevicePixels(width),
                height: DevicePixels(height),
            };
            atlas
                .get_or_insert_with(
                    AtlasKey::Image(RenderImageParams {
                        image_id: ImageId(image_id),
                        frame_index: 0,
                    }),
                    &mut || {
                        Ok(Some((
                            size,
                            Cow::Owned(vec![0; (width * height * 4) as usize]),
                        )))
                    },
                )?
                .context("tile should be allocated")?;
            flush(&atlas);
            assert_eq!(
                atlas.take_dropped_textures(),
                staged_directly,
                "{width}x{height}"
            );
        }
        Ok(())
    }

    #[test]
    fn oversized_tiles_use_dedicated_exact_size_textures() -> anyhow::Result<()> {
        let (device, queue, _validation) = test_device_and_queue()?;
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);

        let wide = Size {
            width: DevicePixels(1400),
            height: DevicePixels(300),
        };
        let small = Size {
            width: DevicePixels(32),
            height: DevicePixels(32),
        };

        let wide_key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(1),
            frame_index: 0,
        });
        let small_key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(2),
            frame_index: 0,
        });

        let wide_tile = atlas
            .get_or_insert_with(wide_key.clone(), &mut || {
                Ok(Some((wide, Cow::Owned(vec![0u8; 1400 * 300 * 4]))))
            })?
            .context("wide tile should be allocated")?;
        let small_tile = atlas
            .get_or_insert_with(small_key, &mut || {
                Ok(Some((small, Cow::Owned(vec![0u8; 32 * 32 * 4]))))
            })?
            .context("small tile should be allocated")?;

        assert_ne!(wide_tile.texture_id, small_tile.texture_id);
        {
            let lock = atlas.state.borrow();
            let wide_texture = lock
                .backend
                .storage
                .get(wide_tile.texture_id)
                .context("wide texture should exist")?;
            assert_eq!(wide_texture.texture.width(), 1400);
            assert_eq!(wide_texture.texture.height(), 300);
        }

        assert!(!atlas.take_dropped_textures());
        atlas.remove(&wide_key);
        assert!(atlas.get_texture_info(wide_tile.texture_id).is_none());
        assert!(atlas.get_texture_info(small_tile.texture_id).is_some());
        assert!(atlas.take_dropped_textures());
        assert!(!atlas.take_dropped_textures());
        Ok(())
    }

    #[test]
    fn transient_and_small_keeper_cycles_do_not_fragment_pages() -> anyhow::Result<()> {
        let (device, queue, _validation) = test_device_and_queue()?;
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);

        let make_key = |image_id: usize| {
            AtlasKey::Image(RenderImageParams {
                image_id: ImageId(image_id),
                frame_index: 0,
            })
        };
        let insert = |key: AtlasKey, size: Size<DevicePixels>| {
            let byte_count = (size.width.0 as usize) * (size.height.0 as usize) * 4;
            atlas
                .get_or_insert_with(key, &mut || {
                    Ok(Some((size, Cow::Owned(vec![0u8; byte_count]))))
                })
                .expect("allocation should succeed")
                .expect("callback returns Some")
        };

        for (base_id, transient_side) in [(0usize, 1000i32), (100usize, 500i32)] {
            let transient_size = Size {
                width: DevicePixels(transient_side),
                height: DevicePixels(transient_side),
            };
            let keeper_size = Size {
                width: DevicePixels(8),
                height: DevicePixels(8),
            };
            for step in 0..17 {
                let transient_key = make_key(base_id + step * 2);
                let keeper_key = make_key(base_id + step * 2 + 1);
                insert(transient_key.clone(), transient_size);
                insert(keeper_key, keeper_size);
                atlas.remove(&transient_key);
            }
        }

        let live_polychrome_textures = atlas
            .state
            .borrow()
            .backend
            .storage
            .polychrome_textures
            .textures
            .iter()
            .filter(|slot| slot.is_some())
            .count();
        assert_eq!(live_polychrome_textures, 1);
        Ok(())
    }

    #[test]
    fn remove_cancels_pending_upload_on_shared_packed_texture() -> anyhow::Result<()> {
        let (device, queue, _validation) = test_device_and_queue()?;
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);

        let keeper_key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(1),
            frame_index: 0,
        });
        let transient_key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(2),
            frame_index: 0,
        });
        let small = Size {
            width: DevicePixels(32),
            height: DevicePixels(32),
        };

        let keeper_tile = atlas
            .get_or_insert_with(keeper_key, &mut || {
                Ok(Some((small, Cow::Owned(vec![0u8; 32 * 32 * 4]))))
            })?
            .context("keeper tile should be allocated")?;
        let transient_tile = atlas
            .get_or_insert_with(transient_key.clone(), &mut || {
                Ok(Some((small, Cow::Owned(vec![1u8; 32 * 32 * 4]))))
            })?
            .context("transient tile should be allocated")?;
        assert_eq!(keeper_tile.texture_id, transient_tile.texture_id);

        atlas.remove(&transient_key);
        let pending_uploads = &atlas.state.borrow().backend.pending_uploads;
        assert_eq!(pending_uploads.len(), 1);
        assert!(pending_uploads.contains_key(&(keeper_tile.texture_id, keeper_tile.tile_id.0)));
        Ok(())
    }

    #[test]
    fn tiny_tile_churn_does_not_overlap_live_tile() -> anyhow::Result<()> {
        let (device, queue, _validation) = test_device_and_queue()?;
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);

        let total = 65_535usize;
        let tiny = Size {
            width: DevicePixels(1),
            height: DevicePixels(1),
        };
        let mut tiles = Vec::with_capacity(total);
        for index in 0..total {
            let key = AtlasKey::Image(RenderImageParams {
                image_id: ImageId(index + 1),
                frame_index: 0,
            });
            let tile = atlas
                .get_or_insert_with(key, &mut || {
                    Ok(Some((tiny, Cow::Borrowed(&[0u8, 0, 0, 255]))))
                })?
                .context("tiny tile should be allocated")?;
            tiles.push(tile);
        }

        let keeper_tile = *tiles.last().context("keeper tile should exist")?;
        for index in 0..(total - 1) {
            atlas.remove(&AtlasKey::Image(RenderImageParams {
                image_id: ImageId(index + 1),
                frame_index: 0,
            }));
        }

        let replacement = atlas
            .get_or_insert_with(
                AtlasKey::Image(RenderImageParams {
                    image_id: ImageId(total + 1),
                    frame_index: 0,
                }),
                &mut || Ok(Some((tiny, Cow::Borrowed(&[255u8, 0, 0, 255])))),
            )?
            .context("replacement tile should be allocated")?;

        if replacement.texture_id == keeper_tile.texture_id {
            assert_ne!(replacement.bounds.origin, keeper_tile.bounds.origin);
        }

        let mono_size = Size {
            width: DevicePixels(1),
            height: DevicePixels(8),
        };
        let mono_bytes = [255u8; 8];
        let mut mono_tiles = Vec::with_capacity(total);
        for index in 0..total {
            let key = AtlasKey::Svg(gpui::RenderSvgParams {
                path: gpui::SharedString::from(format!("g{index}")),
                size: mono_size,
            });
            let tile = atlas
                .get_or_insert_with(key, &mut || {
                    Ok(Some((mono_size, Cow::Borrowed(&mono_bytes))))
                })?
                .context("monochrome tile should be allocated")?;
            mono_tiles.push(tile);
        }

        let mono_keeper = *mono_tiles.last().context("mono keeper should exist")?;
        for index in 0..(total - 1) {
            atlas.remove(&AtlasKey::Svg(gpui::RenderSvgParams {
                path: gpui::SharedString::from(format!("g{index}")),
                size: mono_size,
            }));
        }

        let mono_replacement = atlas
            .get_or_insert_with(
                AtlasKey::Svg(gpui::RenderSvgParams {
                    path: gpui::SharedString::from("g_replacement"),
                    size: mono_size,
                }),
                &mut || Ok(Some((mono_size, Cow::Borrowed(&mono_bytes)))),
            )?
            .context("monochrome replacement should be allocated")?;

        if mono_replacement.texture_id == mono_keeper.texture_id {
            assert_ne!(mono_replacement.bounds.origin, mono_keeper.bounds.origin);
        }
        Ok(())
    }

    #[test]
    fn clear_reports_glyphs_invalidated_once() -> anyhow::Result<()> {
        let (device, queue, _validation) = test_device_and_queue()?;
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);

        assert!(!atlas.take_glyphs_invalidated());
        atlas.clear();
        assert!(atlas.take_glyphs_invalidated());
        assert!(!atlas.take_glyphs_invalidated());
        Ok(())
    }
}
