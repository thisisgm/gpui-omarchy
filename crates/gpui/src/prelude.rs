//! The GPUI prelude is a collection of traits and types that are widely used
//! throughout the library. It is recommended to import this prelude into your
//! application to avoid having to import each trait individually.

#[cfg(all(not(target_family = "wasm"), any(test, feature = "test-support")))]
pub use crate::TestForegroundExecutorExt as _;
pub use crate::{
    AppContext as _, Context, Element, GlobalContext, InteractiveElement, IntoElement,
    ParentElement, Refineable, Render, RenderOnce, StatefulInteractiveElement, Styled, StyledImage,
    TaskExt as _, WindowContext, util::FluentBuilder,
};
#[cfg(any(test, feature = "test-support"))]
pub use crate::{TestBackgroundExecutorExt as _, TestEntityExt as _};

#[allow(deprecated)]
pub use crate::{BorrowAppContext, VisualContext};
