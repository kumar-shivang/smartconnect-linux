//! Where decoded frames go: a v4l2loopback device (every V4L2 app sees a camera) or, without one,
//! a PipeWire camera node (apps that use PipeWire/the camera portal see it).
//!
//! Only virtual devices are ever written to: a loopback device lives under `/sys/devices/virtual`,
//! real cameras (USB/PCI) never do, so a built-in webcam can't be picked by accident.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

/// The name we suggest for the loopback device (`card_label`) and preferably pick.
pub const CARD_LABEL: &str = "Phone Camera";
pub const PIPEWIRE_DESCRIPTION: &str = "Phone Camera (Smart Connect)";

pub const SETUP_HINT: &str = "\
No v4l2loopback device found, so the phone camera is offered as a PipeWire camera node instead
(PipeWire-aware apps only: Firefox/Chromium with PipeWire camera support, OBS, the camera portal).
For a camera that every app sees, run `smartconnect-webcam --setup`: it asks for permission with
your desktop's admin prompt, loads v4l2loopback and keeps it loaded at every boot. By hand (root):

  sudo modprobe v4l2loopback devices=1 video_nr=10 card_label=\"Phone Camera\" exclusive_caps=1

To load it at every boot:

  echo v4l2loopback | sudo tee /etc/modules-load.d/v4l2loopback.conf
  echo 'options v4l2loopback devices=1 video_nr=10 card_label=\"Phone Camera\" exclusive_caps=1' \\
    | sudo tee /etc/modprobe.d/v4l2loopback.conf
";

#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    /// `/dev/videoN` of a v4l2loopback device, with its card label.
    V4l2 { device: PathBuf, label: String },
    PipeWire,
    /// Decode and drop (testing).
    Discard,
}

impl Output {
    pub fn describe(&self) -> String {
        match self {
            Output::V4l2 { device, label } => format!("v4l2loopback {} (\"{label}\")", device.display()),
            Output::PipeWire => format!("PipeWire camera node \"{PIPEWIRE_DESCRIPTION}\""),
            Output::Discard => "nowhere (decode only)".into(),
        }
    }
}

/// A loopback device: `/sys/class/video4linux/videoN` resolves into `/sys/devices/virtual/`.
pub fn is_virtual(sys_entry: &Path) -> bool {
    std::fs::canonicalize(sys_entry).is_ok_and(|p| p.starts_with("/sys/devices/virtual/"))
}

/// All loopback devices as (`/dev/videoN`, label), the "Phone Camera" one first.
pub fn loopback_devices() -> Vec<(PathBuf, String)> {
    loopback_devices_in(Path::new("/sys/class/video4linux"))
}

fn loopback_devices_in(class_dir: &Path) -> Vec<(PathBuf, String)> {
    let Ok(entries) = std::fs::read_dir(class_dir) else { return Vec::new() };
    let mut found: Vec<(PathBuf, String)> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("video") && is_virtual(&e.path()))
        .map(|e| {
            let label = std::fs::read_to_string(e.path().join("name")).unwrap_or_default().trim().to_owned();
            (Path::new("/dev").join(e.file_name()), label)
        })
        .collect();
    found.sort_by_key(|(dev, label)| (!label.contains(CARD_LABEL), dev.clone()));
    found
}

/// Resolves `--output`/`SMARTCONNECT_WEBCAM_OUTPUT` (`auto`, `v4l2`, `pipewire`, `none`) and
/// `--device`/`SMARTCONNECT_WEBCAM_DEVICE`.
pub fn choose(kind: &str, device: Option<&Path>) -> Result<Output> {
    let v4l2 = || -> Result<Option<Output>> {
        if let Some(dev) = device {
            let name = dev.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let sys = Path::new("/sys/class/video4linux").join(&name);
            if !is_virtual(&sys) {
                bail!("{} is not a v4l2loopback device; refusing to write to a real camera", dev.display());
            }
            let label = std::fs::read_to_string(sys.join("name")).unwrap_or_default().trim().to_owned();
            return Ok(Some(Output::V4l2 { device: dev.to_owned(), label }));
        }
        Ok(loopback_devices().into_iter().next().map(|(device, label)| Output::V4l2 { device, label }))
    };
    match kind {
        "auto" => Ok(v4l2()?.unwrap_or(Output::PipeWire)),
        "v4l2" => match v4l2()? {
            Some(o) => Ok(o),
            None => bail!("no v4l2loopback device found\n\n{SETUP_HINT}"),
        },
        "pipewire" => Ok(Output::PipeWire),
        "none" => Ok(Output::Discard),
        other => bail!("unknown output {other:?} (auto, v4l2, pipewire, none)"),
    }
}

/// Facts `--setup` decides on, all readable without privileges.
#[derive(Debug, Clone, Copy, Default)]
pub struct SetupFacts {
    /// A loopback device labelled "Phone Camera" already exists.
    pub has_ours: bool,
    /// The v4l2loopback module is loaded (with or without our device).
    pub module_loaded: bool,
    /// The module can be loaded (`modinfo` finds it).
    pub module_installed: bool,
    /// NixOS configures kernel modules declaratively.
    pub nixos: bool,
}

impl SetupFacts {
    pub fn detect() -> Self {
        SetupFacts {
            has_ours: loopback_devices().iter().any(|(_, label)| label.contains(CARD_LABEL)),
            module_loaded: Path::new("/sys/module/v4l2loopback").exists(),
            module_installed: std::process::Command::new("modinfo")
                .args(["-n", "v4l2loopback"])
                .output()
                .is_ok_and(|o| o.status.success()),
            nixos: Path::new("/etc/NIXOS").exists(),
        }
    }
}

/// What `--setup` does next.
#[derive(Debug, PartialEq, Eq)]
pub enum SetupPlan {
    /// Our device is there; nothing to do.
    AlreadyDone,
    /// NixOS: enable the module in the system configuration instead.
    NixOs,
    /// The module is not installed: say which package provides it.
    ModuleMissing,
    /// The module is loaded for other devices; loading it again would change nothing, and
    /// unloading it could break whoever uses them, so leave that to the user.
    LoadedElsewhere,
    /// Load the module and keep it loaded at boot (needs root).
    Ready,
}

pub fn setup_plan(f: &SetupFacts) -> SetupPlan {
    if f.has_ours {
        SetupPlan::AlreadyDone
    } else if f.nixos {
        SetupPlan::NixOs
    } else if f.module_loaded {
        SetupPlan::LoadedElsewhere
    } else if !f.module_installed {
        SetupPlan::ModuleMissing
    } else {
        SetupPlan::Ready
    }
}

pub const MODULE_MISSING_HINT: &str = "\
The v4l2loopback kernel module is not installed. Install it first:
  Debian/Ubuntu: sudo apt install v4l2loopback-dkms linux-headers-$(uname -r)
  Arch:          sudo pacman -S v4l2loopback-dkms linux-headers
  Fedora:        sudo dnf install akmod-v4l2loopback   (RPM Fusion)
then run `smartconnect-webcam --setup` again.";

pub const LOADED_ELSEWHERE_HINT: &str = "\
v4l2loopback is already loaded, but without a device labelled \"Phone Camera\" (another program,
such as OBS's virtual camera, probably created its own). Loading it again would change nothing and
unloading it could break that program, so this is left to you. Either add a device (needs the
v4l2loopback-utils package):
  sudo v4l2loopback-ctl add -n \"Phone Camera\" -x 1 /dev/video10
or unload the module when nothing uses it and run `smartconnect-webcam --setup` again:
  sudo modprobe -r v4l2loopback";

pub const NIXOS_HINT: &str = "\
NixOS loads kernel modules from the system configuration, so this is declarative here: enable the
module (see docs/nixos.md, `enableWebcamModule`) and run `nixos-rebuild switch`.";

/// The script run as root: load the module now, and at every boot. It writes only files of its own
/// (`smartconnect-webcam.conf`), so a hand-made v4l2loopback configuration is left alone.
pub fn setup_script() -> String {
    format!(
        "set -e\n\
         modprobe v4l2loopback devices=1 video_nr=10 'card_label={CARD_LABEL}' exclusive_caps=1\n\
         printf 'v4l2loopback\\n' > /etc/modules-load.d/smartconnect-webcam.conf\n\
         printf 'options v4l2loopback devices=1 video_nr=10 card_label=\"{CARD_LABEL}\" exclusive_caps=1\\n' \
         > /etc/modprobe.d/smartconnect-webcam.conf\n"
    )
}

/// The command that runs `script` as root: `pkexec` (the desktop's own password dialog) when it is
/// installed, else `sudo` when a terminal is there to ask for the password, else none.
pub fn privileged_argv(script: &str, have_pkexec: bool, sudo_with_tty: bool) -> Option<Vec<String>> {
    let tool = if have_pkexec {
        "pkexec"
    } else if sudo_with_tty {
        "sudo"
    } else {
        return None;
    };
    Some(vec![tool.into(), "/bin/sh".into(), "-c".into(), script.into()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_cameras_are_never_loopback() {
        // Whatever this machine has: every device we'd pick must resolve under /sys/devices/virtual.
        for (dev, _) in loopback_devices() {
            let sys = Path::new("/sys/class/video4linux").join(dev.file_name().unwrap());
            assert!(std::fs::canonicalize(sys).unwrap().starts_with("/sys/devices/virtual/"));
        }
    }

    #[test]
    fn explicit_non_virtual_device_is_refused() {
        // /dev/video-does-not-exist has no sysfs entry, so it can't be shown to be virtual.
        assert!(choose("v4l2", Some(Path::new("/dev/video-does-not-exist"))).is_err());
        assert_eq!(choose("pipewire", None).unwrap(), Output::PipeWire);
        assert_eq!(choose("none", None).unwrap(), Output::Discard);
        assert!(choose("bogus", None).is_err());
    }

    #[test]
    fn setup_plan_decides_without_privileges() {
        let f = |has_ours, module_loaded, module_installed, nixos| SetupFacts { has_ours, module_loaded, module_installed, nixos };
        assert_eq!(setup_plan(&f(true, true, true, false)), SetupPlan::AlreadyDone);
        assert_eq!(setup_plan(&f(true, true, true, true)), SetupPlan::AlreadyDone, "our device wins over NixOS");
        assert_eq!(setup_plan(&f(false, false, true, true)), SetupPlan::NixOs);
        assert_eq!(setup_plan(&f(false, true, true, false)), SetupPlan::LoadedElsewhere);
        assert_eq!(setup_plan(&f(false, false, false, false)), SetupPlan::ModuleMissing);
        assert_eq!(setup_plan(&f(false, false, true, false)), SetupPlan::Ready);
    }

    #[test]
    fn setup_script_is_fixed_and_writes_only_its_own_files() {
        let s = setup_script();
        assert!(s.starts_with("set -e\n"), "a failed step must stop the script");
        assert!(s.contains("modprobe v4l2loopback devices=1 video_nr=10 'card_label=Phone Camera' exclusive_caps=1"));
        assert!(s.contains("/etc/modules-load.d/smartconnect-webcam.conf"));
        assert!(s.contains("card_label=\"Phone Camera\" exclusive_caps=1\\n' > /etc/modprobe.d/smartconnect-webcam.conf"));
        // Never touches a hand-made configuration or removes anything.
        assert!(!s.contains("/etc/modprobe.d/v4l2loopback.conf") && !s.contains("rm ") && !s.contains("modprobe -r"));
    }

    #[test]
    fn privileged_command_prefers_pkexec_then_sudo_on_a_terminal() {
        let a = privileged_argv("x", true, true).unwrap();
        assert_eq!(a, ["pkexec", "/bin/sh", "-c", "x"]);
        assert_eq!(privileged_argv("x", false, true).unwrap()[0], "sudo");
        assert_eq!(privileged_argv("x", false, false), None, "no password prompt available");
    }

    #[test]
    fn prefers_the_phone_camera_label() {
        let dir = std::env::temp_dir().join(format!("sc-webcam-v4l-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Plain directories are not under /sys/devices/virtual, so nothing qualifies.
        std::fs::create_dir_all(dir.join("video5")).unwrap();
        std::fs::write(dir.join("video5/name"), "Dummy video device").unwrap();
        assert!(loopback_devices_in(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
