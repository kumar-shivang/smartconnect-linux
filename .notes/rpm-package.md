# RPM package

## What

`./build-rpm.sh` builds binary and source RPMs of the checkout into `dist/`. The package holds the eight
programs, the user unit, the launcher and icon, the hidden display-helper entry, the *Send to phone*
entries (Open With, KDE service menu, a GNOME Files script to copy) and the Noctalia plugin.

## How

- `build-rpm.sh` packs `git ls-files --cached --others --exclude-standard` as the source archive, runs
  `rpmbuild -ba` with `dist/rpmbuild` as `_topdir`, and moves the results to `dist/`. It refuses to run
  when the spec's `Version` differs from `Cargo.toml`.
- Where it builds: on the system when `rpmspec -q --buildrequires` lists only installed packages, else in
  a Fedora container. The container image is built from the spec alone (`dnf builddep`), so it is reused
  until the spec changes. Crates and the target directory live in the volume `smartconnect-rpm-cache`.
- `packaging/rpm/smartconnect-linux.spec`: rewrites the unit and every `Exec=` to `/usr/bin`; `%check`
  runs `desktop-file-validate` and the workspace tests (`--without check` skips the tests); the systemd
  user scriptlets handle presets and upgrades.

## Why

- **Working tree, not a release archive:** same purpose as the PKGBUILD, a package of what you have. The
  crates are downloaded in `%build`, so it can't go through Koji or an offline mock as it is; that would
  need vendored crates.
- **`_lto_cflags` off:** same `ring` link failure as with makepkg's `lto` option, see
  [packaging-and-workspace.md](packaging-and-workspace.md).
- **Distribution Rust flags off, no debug package:** they mean full debug information and one codegen unit
  for every crate. Cargo's release profile is what the other packages ship. Without a debug package rpm doesn't strip, so
  the spec does (`install -s`).
- **Weak dependencies:** GStreamer plugins and `avahi-tools` are needed for the basic functions and
  invisible to rpm's dependency generator, so they are `Requires`. What serves one feature (`fuse3`,
  `wl-clipboard`, `bluez`, …) is `Recommends`. `x264enc` is only in RPM Fusion, hence `Suggests`.
- **Package names, not `pkgconfig()`, at run time:** the names are Fedora's. openSUSE names the GStreamer
  plugins differently, so the spec doesn't work there unchanged.

## Verified

Fedora 45, aarch64: container build with the test suite; install in a clean container (`rpm -V`, every
program starts and finds its libraries, GLib reads the pt_BR names from the installed entries), removal;
`rpmlint` (left: no changelog, no manual pages, the explicit `libnice-gstreamer1`). In that clean install
`avdec_h264` and `x264enc` are missing, as expected without RPM Fusion. **Not verified:** a native build
(`--native`), Docker, x86_64, other Fedora releases, upgrades, a phone.
