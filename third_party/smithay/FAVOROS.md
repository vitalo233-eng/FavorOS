# Smithay for FavorOS

Smithay v0.7.0 (a166cf4c94b5aedc332a65aa1dd753e8148829c3), sources only, used through
`[patch]` in the workspace `Cargo.toml`. License: MIT (LICENSE.txt).

Changes:
- `src/xwayland/xwm/mod.rs`, CreateNotify: an X11 window's first geometry is mapped with the
  real (fractional) client scale; it was cast to an integer, so at 150 % new X11 windows got
  X server coordinates as logical ones (wrong place and size until their first move).
- `src/backend/renderer/pixman/mod.rs`: opaque textures drawn with alpha blend with what is below
  (they faded to black); scaled textures repeat their edge pixels (edges were half-transparent);
  `PixmanFrame::set_rounded_clip` cuts textures to a rounded rectangle.

- `input/keyboard/mod.rs` `KeyboardHandle::input`: when the filter intercepts the release of a
  key whose press was forwarded, the release is still forwarded. Alt let go to end Alt+Tab (or a
  layout switch on Shift+Alt) otherwise stayed down for the client, and for the next client to get
  focus (told of every forwarded key still held), until Alt was pressed again.
  `KeyboardHandle::is_forwarded`: whether the client was told of a key that is down.
- `wayland/selection/data_device`: `ClientDndGrabHandler::moved` and `carries_window`, for
  `xdg_toplevel_drag_v1` (a torn off browser tab moves with the drag and stays where it is let go).
- `XdgForeignState::exported_surface`: the window a portal dialog belongs to.
- `TextInputHandle::field`, `is_told_by` and `commit_text`: the text field that has the keys, what is typed there and
  typing into it, for the on-screen keyboard.
- `X11Surface::set_keeps_input_focus`: the keyboard is handed over again once the `wl_surface` is there without
  the X11 window losing its focus for a moment (a fullscreen game minimized itself on that).
- `X11Surface::icon`: the window's own picture (`_NET_WM_ICON`), reported by `WmWindowProperty::Icon`.
- `X11Surface::release_input_focus`: ends what `set_keeps_input_focus` left; the X11 focus stays with a game while the shell borrows the keys.
- `X11Surface::steam_game`: the `STEAM_GAME` property (the dock finds the game's icon and name by it).
- `backend/drm/compositor`: on NVIDIA the replaced buffer of the swapchain is kept back for one more flip. The driver
  reports a flip while the old buffer is still being read; drawing into it at once showed unfinished frames (windows
  below through the ones above, triangles missing in panels), more so with a game keeping the GPU busy.
