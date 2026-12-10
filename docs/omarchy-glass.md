# Omarchy glass on Wayland

## Give the application control of alpha

Set `WindowOptions::window_background` to
`WindowBackgroundAppearance::Transparent` for pixel alpha. Paint translucent
backgrounds and keep the text color's alpha at 1.0. Set
`WindowOptions::app_id` before opening each toplevel so Hyprland can match the
Wayland application ID as its window class. Include secondary windows such as
pickers and dialogs when they have separate IDs.
[Window options](../crates/gpui-pre/src/platform.rs)
[Wayland window setup](../crates/gpui-pre-linux/src/linux/wayland/window.rs)

Set the matched windows' effective compositor opacity to 1.0, including when
inactive. In Hyprland, place the app-specific rule after any broader Glassy
opacity rule, and use absolute overrides such as the following for active,
inactive, and fullscreen windows. Check the class of each toplevel with
`hyprctl clients`. [Hyprland window rules](https://wiki.hypr.land/0.55.0/configuring/basics/window-rules/)

```lua
hl.window_rule({
    match = { class = [[^org\.example\.Files(\.Picker)?$]] },
    opacity = "1.0 override 1.0 override 1.0 override",
})
```

This example covers `org.example.Files` and `org.example.Files.Picker`. A
whole-window opacity of 0.75 reduces even fully opaque glyphs to 75% and
multiplies an already translucent ground at 0.8 down to 0.6. Matching both IDs
keeps the picker from inheriting that second fade.

Choose `WindowBackgroundAppearance::Blurred` to use pixel alpha and request
desktop blur where Wayland exposes the KDE blur manager. The fork creates and
commits the blur object if that protocol is available. On Hyprland, desktop
blur can come from the compositor's own configuration for a transparent
window. [Wayland blur setup](../crates/gpui-pre-linux/src/linux/wayland/window.rs)

## Surface alpha and opaque regions

The Wayland backend combines the requested background with the decoration mode
before creating the renderer. When the surface has no decoration protocol
object, the backend falls back to client decorations. Client decorations or
any non-opaque background select the transparent renderer configuration.
WGPU prefers premultiplied composition for that configuration and opaque
composition for the opaque configuration. It tries `Inherit` next, then the
first mode the surface reports. Starting with the alpha mode that the initial
window settings require avoids rebuilding pipelines when those settings are
applied. A later change in the selected mode can reconfigure the surface.
[Wayland window setup](../crates/gpui-pre-linux/src/linux/wayland/window.rs)
[WGPU renderer](../crates/gpui-pre-wgpu/src/wgpu_renderer.rs)

Only an `Opaque` window with server decorations advertises a full opaque
region. Client decorations can have translucent corners, so a client-decorated
window clears the hint, as do `Transparent` and `Blurred` windows. When the
size or scale changes, the backend refreshes the hint using the current
surface's logical size, including while fullscreen. A duplicate size and scale
skips the update. Changes to decorations or background appearance also refresh
the hint. [Wayland window updates](../crates/gpui-pre-linux/src/linux/wayland/window.rs)
[Opaque region implementation](../crates/gpui-pre-linux/src/linux/wayland/opaque_region.rs)

## Blur within a GPUI window

`Styled::backdrop_blur` blurs GPUI pixels already painted in the same frame.
WGPU copies the relevant part of the frame, downsamples it, applies horizontal
and vertical Gaussian passes, and composites the result within the element's
bounds, rounded corners, and content mask. The blur follows the element's
opacity. The element's fill and content paint afterward and stay sharp. The
effect is skipped if the render target lacks `COPY_SRC` support. Use
compositor blur for desktop pixels visible through the window.
[Style paint order](../crates/gpui-pre/src/style.rs)
[WGPU backdrop blur](../crates/gpui-pre-wgpu/src/wgpu_renderer.rs)

## Contrast on translucent grounds

Use a floor of 4.5:1 for ordinary text and 3.0:1 for icons and chevrons that
convey information or identify a control. Measure the ink against the ground
the user sees. Composite each translucent background or surface over dark and
light backdrops, then composite each state wash over that result in paint
order. Include the plain ground and every applicable state, such as focus,
selection, marked, hover, and drop. If an ink itself has alpha, composite it
over that ground before measuring. Compute WCAG relative luminance from the
resulting sRGB colors and use `(L_lighter + 0.05) / (L_darker + 0.05)`.
[WCAG 2.2 text contrast](https://www.w3.org/TR/WCAG22/#contrast-minimum)
[WCAG 2.2 non-text contrast](https://www.w3.org/TR/WCAG22/#non-text-contrast)

For automatic glass, choose the lowest ground alpha for which adjusted inks
meet the floors across the backdrops and washes your app supports. Preserve
the palette's luminance order as you adjust them. Primary ink should stay
lighter than secondary ink in light-on-dark palettes and darker in
dark-on-light palettes. Keep this palette and contrast policy in the
application.

Flea checked its automatic glass recipe at effective compositor opacity 1.0
across 23 stock Omarchy palettes. Its test grounds included black (`#000000`)
and a light blurred backdrop (`#bfbfbf`), with 18% focused and unfocused cursor
washes and a 12% marked wash on automatic glass. Across the tested grounds,
primary, muted, and metadata text had a minimum contrast of 4.5004:1. Flea also
required a 1.25:1 separation between primary and each secondary ink in the
palette's luminance direction. A separate test of row icons and disclosure
chevrons, including hover and drop states, measured a minimum of 3.004705:1.
Use backdrop samples that reflect your own compositor settings.
