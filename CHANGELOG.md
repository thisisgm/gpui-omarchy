# Changelog

## Unreleased

- X11 drop targets answer drag sources with their real result: `XdndStatus` and `XdndFinished` reject a drag that has no local files, and an accepted drop is reported as a copy after it is delivered. A source that sends no data within 2 seconds is rejected, and a drag that ends cannot leave its files to the next one.
- When a window closes while dragged files are over it, the app forgets those files, even if it was the last window or closed while another window was drawn. Closing another window does not end the drag.
- When the app starts or stops a drag while the platform still drags an earlier one, or while a window is drawn, the earlier drag can no longer come back, drop the new drag's value, or end it. A payload callback that replaces its drag no longer sends its payload out with the new one. A release drops or ends only the drag it began with, not one that a listener starts during it.
- Files that another app drags into the window where an earlier platform drag began no longer bring that drag back. On Wayland each outgoing drag carries a private type in its offer, and only that offer restores it, as the new `FileDropEvent::OwnDragEntered`. While a drag that began in the app is active, a platform drag neither moves it, nor gives it to the platform, nor allocates a payload. Files that enter while a window is drawn end an earlier platform drag that the draw still holds, and files that the app declined stay declined after the drag that kept them out ends.
- A platform drop that the app did not release is reported to the drag source as refused: `XdndFinished` says 0 with no action, and Wayland does the same unless an `on_native_drop` callback took the drop. `DispatchEventResult::file_drop_accepted` carries the result. A mouse up or a platform drop during a draw also ends the drag.
- X11 file drops prefer `text/uri-list` and land at the position the source sent.
- `Window::set_input_region` works on X11 through the SHAPE extension, and `Window::request_attention` works on Wayland through xdg-activation, where the compositor decides how to show it.
- `Window::window_title` returns the title on X11 and Wayland, and in headless and test windows.
- X11 windows open at the requested position, honor `window_min_size` in device pixels, stay maximized when minimized, and report themselves hidden when the window manager minimizes them without unmapping.
- On Wayland, a window that leaves the maximized state takes the compositor's size at once, and keys that the keymap does not repeat no longer repeat.
- With the `xdg-portal` feature, text in `TextRenderingMode::PlatformDefault` follows the desktop's `font-antialiasing` and `font-rgba-order` settings.
- The error of a window that finds no usable GPU says why each adapter and each backend was rejected.
- On X11 servers that enable detectable auto-repeat, GPUI marks repeat key presses as held so apps can distinguish them from fresh presses. The mark survives focus changes and slow input methods. `OMARCHY-PATCHES.md` names the cases in which it can be wrong.
