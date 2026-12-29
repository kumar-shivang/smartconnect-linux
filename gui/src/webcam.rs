//! The Phone tab's "Phone camera" notice.
//!
//! Chrome, Zoom and Teams list V4L2 cameras only. Without a v4l2loopback device the phone camera is
//! just a PipeWire node, which they don't show. This module decides whether to offer the one-time
//! setup and runs it: `smartconnect-webcam --setup` does the real work (it asks for permission with
//! the desktop's admin prompt), so the button and the command line behave the same.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The label of the loopback device the helper creates and writes to.
const CARD_LABEL: &str = "Phone Camera";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// Nothing to say: no helper installed, or the device is there.
    Hidden,
    /// Offer the setup button.
    Offer,
    /// NixOS loads modules from the system configuration: explain, no button.
    NixOs,
}

pub fn notice_for(helper_installed: bool, has_device: bool, nixos: bool) -> Notice {
    if !helper_installed || has_device {
        Notice::Hidden
    } else if nixos {
        Notice::NixOs
    } else {
        Notice::Offer
    }
}

/// What the Phone tab should show right now (cheap: a few small files under `/sys`).
pub fn notice() -> Notice {
    notice_for(helper_installed(), has_loopback_device(), Path::new("/etc/NIXOS").exists())
}

fn helper() -> PathBuf {
    crate::mirror::binary("smartconnect-webcam")
}

fn helper_installed() -> bool {
    let h = helper();
    h.is_file() || std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(&h).is_file()))
}

/// A virtual (loopback) video device labelled "Phone Camera". Real cameras never live under
/// `/sys/devices/virtual`, so a built-in webcam can't be mistaken for it.
fn has_loopback_device() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/video4linux") else { return false };
    entries.flatten().any(|e| {
        e.file_name().to_string_lossy().starts_with("video")
            && std::fs::canonicalize(e.path()).is_ok_and(|p| p.starts_with("/sys/devices/virtual/"))
            && std::fs::read_to_string(e.path().join("name")).is_ok_and(|n| n.contains(CARD_LABEL))
    })
}

/// Runs `smartconnect-webcam --setup` (blocking: it waits for the permission dialog). `Err` carries
/// what the helper said, for the failure dialog.
pub fn run_setup() -> Result<(), String> {
    let out = Command::new(helper()).arg("--setup").output().map_err(|e| tr!("Could not run {bin}: {e}", bin = "smartconnect-webcam", e))?;
    if out.status.success() {
        return Ok(());
    }
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let text = text.trim();
    Err(if text.is_empty() { tr!("Setup was cancelled or did not finish.").to_owned() } else { text.to_owned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_follows_what_is_installed_and_set_up() {
        assert_eq!(notice_for(true, false, false), Notice::Offer);
        assert_eq!(notice_for(true, false, true), Notice::NixOs);
        assert_eq!(notice_for(true, true, false), Notice::Hidden, "device exists: nothing to offer");
        assert_eq!(notice_for(true, true, true), Notice::Hidden);
        assert_eq!(notice_for(false, false, false), Notice::Hidden, "no webcam helper installed");
    }
}
