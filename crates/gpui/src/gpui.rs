#![doc = include_str!("../README.md")]
#![warn(missing_docs)]
#![allow(clippy::type_complexity)] // Not useful, GPUI makes heavy use of callbacks

pub extern crate accesskit;
pub extern crate http_client;
#[cfg(any(test, feature = "test-support"))]
pub extern crate proptest;
/// Subsecond entry points for hot-patching callbacks outside GPUI's render boundaries.
#[cfg(all(
    feature = "hot-reload",
    any(
        target_os = "macos",
        target_os = "linux",
        target_os = "windows",
        target_os = "ios"
    )
))]
pub extern crate subsecond;

extern crate self as gpui;

pub mod colors;
pub mod prelude;
pub mod profiler;

#[macro_use]
mod action;
mod app;
mod arena;
mod asset_cache;
mod assets;
mod atlas;
mod backdrop_blur;
mod color;
#[cfg(any(debug_assertions, feature = "test-support", feature = "devtools"))]
mod dev_state;
mod easing;
mod element;
mod elements;
mod executor;
mod file_system;
mod focus;
mod geometry;
mod gestures;
mod global;
mod image_format;
mod input;
mod inspector;
mod interactive;
mod key_dispatch;
mod keymap;
mod mime;
pub use mime::*;
mod path;
mod platform;
mod platform_scheduler;
mod rest;
mod scene;
mod shared_uri;
mod spring;
mod style;
mod styled;
mod subscription;
mod svg_renderer;
mod taffy;
mod text_system;
mod transformation;
#[cfg(test)]
#[path = "elements/uniform_list_fixed_size_tests.rs"]
mod uniform_list_fixed_size_tests;
mod util;
mod view;
mod window;
mod window_context;

#[cfg(feature = "profiler")]
mod debug_overlay;
#[cfg(feature = "profiler")]
pub use debug_overlay::DebugFrameOverlayMode;

#[cfg(gpui_hot_reload)]
mod hot_reload;
#[cfg(any(
    test,
    target_os = "windows",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "illumos",
    target_family = "wasm",
    feature = "test-support",
    feature = "bench-support"
))]
pub mod queue;

#[cfg(any(test, feature = "bench-support"))]
pub mod randomized_element_tree;

#[cfg(any(test, feature = "test-support", feature = "bench-support"))]
mod bench;
#[cfg(any(test, feature = "test-support", feature = "bench-support"))]
mod seeds;
#[cfg(any(test, feature = "test-support", feature = "bench-support"))]
pub use seeds::calculate_seeds;

#[cfg(any(test, feature = "test-support"))]
pub mod test;
#[cfg(any(test, feature = "test-support"))]
pub use test::{
    Observation, TestBackgroundExecutorExt, TestEntityExt, apply_seed_to_proptest_config, observe,
    run_test, run_test_once, seed_strategy,
};

#[cfg(all(not(target_family = "wasm"), any(test, feature = "test-support")))]
pub use test::TestForegroundExecutorExt;

/// Do not touch, here be dragons for use by gpui_macros and such.
#[doc(hidden)]
pub mod private {
    pub use anyhow;
    #[cfg(feature = "bench-support")]
    pub use criterion;
    pub use inventory;
    pub use rand;
    pub use schemars;
    pub use serde;
    pub use serde_json;
}

#[cfg(any(
    target_os = "windows",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "illumos",
    target_family = "wasm"
))]
pub use queue::{PriorityQueueReceiver, PriorityQueueSender};

pub use accesskit::{Action as AccessibleAction, Orientation, Role, Toggled};
pub(crate) use action::ActionRegistry;
pub use action::{
    Action, ActionBuildError, NoAction, Unbind, generate_list_of_all_registered_actions,
    is_no_action, is_unbind,
};
#[doc(hidden)]
pub use action::{MacroActionBuilder, MacroActionData};
pub use anyhow::Result;
pub use app::*;
pub(crate) use arena::*;
pub use asset_cache::*;
pub use assets::{
    AnyImageCache, AssetSource, BgraImage, DefaultImageDecoder, Image, ImageAssetLoader,
    ImageCache, ImageCacheError, ImageCacheItem, ImageCacheProvider, ImageDecodeLimits,
    ImageDecoder, ImageFrame, ImageId, ImageSource, ImgResourceLoader, RenderImage,
    RenderImageParams, RetainAllImageCache, RetainAllImageCacheProvider, retain_all,
};
pub use atlas::{AtlasTextureId, AtlasTextureKind, AtlasTile, TileId};
pub use backdrop_blur::*;
pub(crate) use color::BackgroundTag;
pub use color::{
    Background, ColorSpace, Hsla, LinearColorStop, Rgba, black, blue, checkerboard, green, hsla,
    linear_color_stop, linear_gradient, opaque_grey, pattern_slash, red, rgb, rgba,
    solid_background, swap_rgba_pa_to_bgra, transparent_black, transparent_white, white, yellow,
};
pub use easing::{
    bounce, ease_in_out, ease_out_quint, heartbeat, linear, pulsating_between, quadratic,
};
pub use element::*;
pub use elements::*;
pub use executor::*;
pub use focus::{FocusHandle, FocusId, WeakFocusHandle};
#[expect(deprecated)]
pub use geometry::legacy_angles::{Percentage, percentage};
pub use geometry::*;
pub use gestures::*;
pub use global::*;
pub use gpui_macros::{
    Action, AppContext, IntoElement, Render, VisualContext, WindowContext, bench, property_test,
    register_action, test,
};
/// Monotonic time used by GPUI frame and executor clocks.
pub use gpui_scheduler::{
    DedicatedBuilder, DedicatedExecutor, FallibleTask, Instant,
    LocalExecutor as SchedulerLocalExecutor, Priority, RunnableMeta, Task, ThreadPriority, Timer,
};
#[cfg(any(test, feature = "test-support"))]
pub use gpui_scheduler::{TestRuntime, TestScheduler, TestSchedulerConfig};
pub use gpui_shared_string::*;
pub use gpui_util::arc_cow::ArcCow;
pub use image_format::*;
pub use input::*;
pub use inspector::*;
pub use interactive::*;
pub(crate) use key_dispatch::*;
pub use keymap::*;
pub use path::*;
pub use platform::*;
pub use profiler::*;
pub use refineable::*;
#[doc(hidden)]
pub use rest::{HighWater, TrimBuffer, TrimLevel, trim_buffer};
pub(crate) use scene::SpriteAnimation;
pub use scene::{
    BorderStyle, ContentMask, DrawOrder, HitboxId, MonochromeSprite, NativeViewId, PaddedBool32,
    PaintNativeView, PaintSurface, PaintedPath, PathPaint, PolychromeSprite, Primitive,
    PrimitiveBatch, Quad, Scene, Shadow, SpriteAnimationId, SubpixelSprite, Underline, quad_depth,
    quad_depth_scale,
};
pub use shared_uri::*;
pub use spring::*;
pub use style::{
    AlignContent, AlignItems, AlignSelf, BoxShadow, Display, Fill, FlexDirection, FlexWrap,
    GridTemplate, GridTemplateMinSize, GridTemplateRefinement, HighlightStyle, JustifyContent,
    JustifyItems, JustifySelf, ObjectFit, Overflow, Position, Style, StyleRefinement, TextOverflow,
    TextStyle, TextStyleRefinement, TextTrim, Visibility, WhiteSpace, combine_highlights,
};
pub use styled::*;
pub use subscription::Subscription;
pub use svg_renderer::{
    ParsedSvg, RenderSvgParams, SMOOTH_SVG_SCALE_FACTOR, SvgFontFamily, SvgRenderer, SvgSize,
    UNTRUSTED_IMAGE_MAX_BYTES, UNTRUSTED_IMAGE_MAX_EDGE, UNTRUSTED_IMAGE_MAX_PIXELS,
};
pub use taffy::{AvailableSpace, LayoutId};
pub use text_system::*;
pub use transformation::{Easing, TimedTransformation, Transformation, TransformationMatrix};
pub use util::{FutureExt, Timeout};
#[doc(hidden)]
pub use view::ViewElement;
pub use view::{AnyView, AnyWeakView, EmptyView, Memo, View, memo};
#[cfg(debug_assertions)]
pub use window::DebugBelow;
pub use window::*;
pub use window_context::WindowContext;
#[deprecated(since = "0.4.0", note = "use WindowContext instead")]
pub use window_context::WindowContext as VisualContext;

#[cfg(not(target_family = "wasm"))]
pub use pollster::block_on;

use std::{any::Any, future::Future};

mod seal {
    /// A mechanism for restricting implementations of a trait to only those in GPUI.
    /// See: <https://predr.ag/blog/definitive-guide-to-sealed-traits-in-rust/>
    pub trait Sealed {}
}

/// A group identifier and its style refinement.
#[deprecated(
    since = "0.4.0",
    note = "use the group styling methods on elements instead"
)]
pub struct GroupStyle {
    /// The identifier for this group.
    pub group: SharedString,
    /// The style applied to the group's children.
    pub style: Box<StyleRefinement>,
}

/// The context trait, allows the different contexts in GPUI to be used
/// interchangeably for certain operations.
pub trait AppContext {
    /// Reads the application without starting an update or flushing effects.
    fn read_app<R>(&self, read: impl FnOnce(&App) -> R) -> R;

    /// Runs an update. Synchronous effects flush when the outermost update ends.
    fn update_app<R>(&mut self, update: impl FnOnce(&mut App) -> R) -> R;

    /// Runs an update in the creation scope shared by [`Self::new`] and
    /// [`Self::insert_entity`]. Window contexts also scope nested creations.
    fn update_for_entity_creation<R>(&mut self, create: impl FnOnce(&mut App) -> R) -> R {
        self.update_app(create)
    }

    /// Create a new entity in the app context.
    #[expect(
        clippy::wrong_self_convention,
        reason = "`App::new` is an ubiquitous function for creating entities"
    )]
    fn new<T: 'static>(&mut self, build_entity: impl FnOnce(&mut Context<T>) -> T) -> Entity<T> {
        self.update_for_entity_creation(|cx| {
            let reservation = cx.reserve_entity_slot();
            cx.insert_reserved_entity(reservation, build_entity)
        })
    }

    /// Reserve a slot for an entity to be inserted later.
    /// The returned [Reservation] allows you to obtain the [EntityId] for the future entity.
    fn reserve_entity<T: 'static>(&mut self) -> Reservation<T> {
        self.update_app(App::reserve_entity_slot)
    }

    /// Insert a new entity in the app context based on a [Reservation] previously obtained from [`reserve_entity`].
    ///
    /// [`reserve_entity`]: Self::reserve_entity
    fn insert_entity<T: 'static>(
        &mut self,
        reservation: Reservation<T>,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Entity<T> {
        self.update_for_entity_creation(|cx| cx.insert_reserved_entity(reservation, build_entity))
    }

    /// Update an entity in the app context.
    #[track_caller]
    fn update_entity<T, R>(
        &mut self,
        handle: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> R
    where
        T: 'static,
    {
        self.update_app(|cx| cx.update_leased_entity(handle, update))
    }

    /// Read an entity from the app context.
    fn read_entity<T, R>(&self, handle: &Entity<T>, read: impl FnOnce(&T, &App) -> R) -> R
    where
        T: 'static,
    {
        self.read_app(|cx| read(handle.read(cx), cx))
    }

    /// Update a window for the given handle.
    #[track_caller]
    fn update_window<T, F>(&mut self, window: AnyWindowHandle, f: F) -> Result<T>
    where
        F: FnOnce(AnyView, &mut Window, &mut App) -> T,
    {
        self.update_app(|cx| cx.update_window_id(window.window_id(), f))
    }

    /// Run `f` against the entity's *current* window — the most recently
    /// rendered window that referenced the entity. Returns `None` if the
    /// entity has no current window or that window is unavailable. See
    /// [`App::with_window`] for the underlying lookup.
    fn with_window<R>(
        &mut self,
        entity_id: EntityId,
        f: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> Option<R> {
        self.update_app(|cx| cx.with_window(entity_id, f))
    }

    /// Read a window off of the application context.
    fn read_window<T, R>(
        &self,
        window: &WindowHandle<T>,
        read: impl FnOnce(Entity<T>, &App) -> R,
    ) -> Result<R>
    where
        T: 'static,
    {
        self.read_app(|cx| Ok(read(cx.window_root(window)?, cx)))
    }

    /// Spawn a future on a background thread
    fn background_spawn<R>(&self, future: impl Future<Output = R> + Send + 'static) -> Task<R>
    where
        R: Send + 'static,
    {
        self.read_app(|cx| cx.background_executor().spawn(future))
    }

    /// Read a global from this app context
    fn read_global<G, R>(&self, callback: impl FnOnce(&G, &App) -> R) -> R
    where
        G: Global,
    {
        self.read_app(|cx| callback(cx.global(), cx))
    }
}

/// Returned by [Context::reserve_entity] to later be passed to [Context::insert_entity].
/// Allows you to obtain the [EntityId] for a entity before it is created.
pub struct Reservation<T>(pub(crate) app::Slot<T>);

impl<T: 'static> Reservation<T> {
    /// Returns the [EntityId] that will be associated with the entity once it is inserted.
    pub fn entity_id(&self) -> EntityId {
        self.0.entity_id()
    }
}

/// A trait for tying together the types of a GPUI entity and the events it can
/// emit.
pub trait EventEmitter<E: Any>: 'static {}

/// A helper trait for auto-implementing certain methods on contexts that
/// can be used interchangeably.
pub trait GlobalContext {
    /// Set a global value on the context.
    fn set_global<T: Global>(&mut self, global: T);
    /// Updates the global state of the given type.
    fn update_global<G, R>(&mut self, f: impl FnOnce(&mut G, &mut Self) -> R) -> R
    where
        G: Global;
    /// Updates the global state of the given type, creating a default if it didn't exist before.
    fn update_default_global<G, R>(&mut self, f: impl FnOnce(&mut G, &mut Self) -> R) -> R
    where
        G: Global + Default;
}

#[deprecated(since = "0.4.0", note = "use GlobalContext instead")]
pub use GlobalContext as BorrowAppContext;

impl<C> GlobalContext for C
where
    C: std::borrow::BorrowMut<App>,
{
    fn set_global<G: Global>(&mut self, global: G) {
        self.borrow_mut().set_global(global)
    }

    #[track_caller]
    fn update_global<G, R>(&mut self, f: impl FnOnce(&mut G, &mut Self) -> R) -> R
    where
        G: Global,
    {
        let mut global = self.borrow_mut().lease_global::<G>();
        let result = f(&mut global, self);
        self.borrow_mut().end_global_lease(global);
        result
    }

    fn update_default_global<G, R>(&mut self, f: impl FnOnce(&mut G, &mut Self) -> R) -> R
    where
        G: Global + Default,
    {
        self.borrow_mut().default_global::<G>();
        self.update_global(f)
    }
}

/// Information about the GPU GPUI is running on.
#[derive(Default, Debug, serde::Serialize, serde::Deserialize, Clone)]
pub struct GpuSpecs {
    /// Whether the GPU is really a fake (like `llvmpipe`) running on the CPU.
    pub is_software_emulated: bool,
    /// The name of the device, as reported by Vulkan.
    pub device_name: String,
    /// The name of the driver, as reported by Vulkan.
    pub driver_name: String,
    /// Further information about the driver, as reported by Vulkan.
    pub driver_info: String,
}
