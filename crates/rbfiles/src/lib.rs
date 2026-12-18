//! `rbfiles`: Android's document picker on the Linux home directory.
//!
//! ```text
//!  Android app --ACTION_OPEN_DOCUMENT--> DocumentsUI --> com.rubisco.files (DocumentsProvider, Java)
//!                                                              |  unix socket, SO_PEERCRED-checked          [protocol]
//!                                                         rbfiles (this crate: roots, scoped access)       [server, fs]
//!                                                              |  openat2(RESOLVE_BENEATH)
//!                                                         the host directories (Documents, Downloads, Pictures, ...)  [config]
//! ```
//!
//! * [`config`]: the allowlist of host directories (`id`, path, read-only / read-write), from `files.conf`, `$RB_FILES_ROOTS` or the user's
//!   XDG directories.
//! * [`fs`]: every file operation, **beneath one root only**: names are validated, paths are resolved with `openat2(RESOLVE_BENEATH |
//!   RESOLVE_NO_MAGICLINKS)` (no `..`, no symlink out, no race between check and use), read-only roots refuse every write.
//! * [`protocol`]: the wire format the Java side speaks (documented in docs/core/desktop-bridges.md section 3).
//! * [`server`]: the socket server (one thread per client, file descriptors for opened files go over `SCM_RIGHTS`).
//! * [`uri`]: Android document URIs <-> host paths (`content://com.rubisco.files.documents/document/<root>%3A<relative path>`).

pub mod config;
pub mod fs;
pub mod protocol;
pub mod server;
pub mod uri;
