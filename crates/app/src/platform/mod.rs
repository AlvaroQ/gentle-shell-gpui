//! OS integration: the single-instance guard, the agents' command shims,
//! the user's `gsd` command, the Dock/window icons, the installed code
//! editors and web browsers, the window's display server on Linux, the power
//! state, whether a terminal's shell is idle, the system's trash, video
//! decoding for backdrops and a USB iPhone's screen (macOS).

pub mod browsers;
#[cfg(any(target_os = "linux", test))]
pub mod desktop_entry;
pub mod display;
pub mod font_metadata;
pub mod gsd;
pub mod icons;
pub mod ides;
pub mod instance;
#[cfg(target_os = "macos")]
pub mod iphone;
pub mod power;
pub mod shell_idle;
pub mod shims;
pub mod trash;
pub mod video;
