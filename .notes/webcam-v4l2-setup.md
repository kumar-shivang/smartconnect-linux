# `smartconnect-webcam --setup`: the phone camera as a real /dev/video device

## What
Chrome (and Zoom, Teams, most apps) list V4L2 cameras only. Without a v4l2loopback device the helper
publishes a PipeWire camera node, which they do not see (Chrome needs a flag). `--setup` creates the loopback
device once: it loads the module with one device labelled "Phone Camera" on `/dev/video10` and keeps it
loaded at boot.

## How
- `webcam/src/output.rs`: `SetupFacts::detect` (device present, module loaded, module installed, NixOS) and the
  pure `setup_plan` choose between AlreadyDone, NixOs, ModuleMissing, LoadedElsewhere and Ready, so only Ready
  asks for privileges. `setup_script` is one fixed script (`modprobe` plus two files named
  `smartconnect-webcam.conf` under `/etc/modules-load.d` and `/etc/modprobe.d`). `privileged_argv` picks
  `pkexec` (graphical admin prompt), else `sudo` when stdin is a terminal, else none.
- `webcam/src/main.rs`: `--setup` runs the plan, then waits up to 3 s for the device and prints what to do
  next; `--dry-run` prints the script instead of running it. The PipeWire fallback message mentions it.

- GUI: `gui/src/webcam.rs` (`notice_for`/`notice`: helper installed? "Phone Camera" loopback device present? NixOS?;
  `run_setup` runs `smartconnect-webcam --setup` and returns its text on failure) and `gui/src/window.rs`
  (`PhonePage` "Phone camera" `PreferencesGroup`, `refresh_webcam_notice` on every phone refresh,
  `setup_webcam` runs the helper with `gio::spawn_blocking` and shows a toast, or an `AlertDialog` with the
  helper's message). The GUI never duplicates the privileged logic: the button and the command line are the
  same code path, and the notice only decides when to show the offer.

## Why
The project never runs sudo on its own (`packaging/install.sh`), so root is requested only on an explicit
`--setup`, through the desktop's own dialog, for a script that never takes user input. Its own config files
mean a hand-made v4l2loopback configuration is never overwritten. A module that is already loaded for
other devices (OBS's virtual camera) is not reloaded, since that could break them; the command prints how to
add a device or reload instead. NixOS configures modules declaratively, so it points to `docs/nixos.md`.

## Verified / not verified
Verified on a machine where the module was loaded by hand: the AlreadyDone path, and the plan and script by unit
tests. Not verified: the pkexec dialog itself, persistence across a reboot, and the notice on screen (it is hidden while the device exists; to see it, stop the webcam and unload v4l2loopback).
