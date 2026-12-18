//! Desktop integration bridges of the Android stack (docs/core/desktop-bridges.md): what makes Android apps feel native in
//! Rubisco OS and on a Linux desktop. Every module is a functional core with a small trait seam to the outside (the Wayland
//! compositor, the session D-Bus, the Android services) so it is tested without any of them; `rbserver` plugs the real ones in.
//!
//! | module | bridge |
//! |---|---|
//! | [`clip`] | Android `ClipboardManager` <-> the Wayland clipboard (text, html, uri lists, images; size limits; sensitive clips stay on Android) |
//! | [`desktop_entry`], [`linux`] | Linux handlers (`.desktop` files) as the virtual package `com.rubisco.linuxbridge`, and their launch through D-Bus / the portal |
//! | [`roles`] | default holders of the Android roles (browser, dialer, sms, home, assistant, gallery): an Android app or `none` |
//! | [`mpris`] | Android `MediaSession`s <-> `org.mpris.MediaPlayer2` on the session bus |
//! | [`screencast`] | `MediaProjection` <-> the `org.freedesktop.portal.ScreenCast` portal (denies cleanly when absent) |
//! | [`dnd`] | drops of Linux drags on Android windows: the `DragEvent` sequence |

pub mod clip;
pub mod desktop_entry;
pub mod dnd;
pub mod fake;
pub mod linux;
pub mod mpris;
pub mod roles;
pub mod screencast;
pub mod wayland_side;
