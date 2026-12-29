# RPM package of the checkout this file lives in. ./build-rpm.sh (repository root) packs the sources
# and runs rpmbuild. The build downloads the crates in Cargo.lock, so it needs the network: it is for
# local builds, not for Fedora's build system.

%bcond check 1

# ring's C code compiled as GCC LTO bitcode can't be linked into the Rust programs (undefined
# ring_core_* symbols).
%global _lto_cflags %{nil}
# The release profile in Cargo.toml applies as it is, without the distribution's Rust flags: they add
# full debug information and build each crate as one unit, which takes several times longer.
%global build_rustflags %{nil}
%global debug_package %{nil}
%global source_date_epoch_from_changelog 0

%global plugin_dir %{_datadir}/%{name}/noctalia-plugin/smart-connect

Name:           smartconnect-linux
Version:        0.1.0
Release:        1%{?dist}
Summary:        Unofficial Linux peer for the Motorola Smart Connect phone app
License:        MIT
URL:            https://github.com/rudrahnpatel/smartconnect-linux
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  cargo >= 1.88
BuildRequires:  rust >= 1.88
BuildRequires:  gcc
BuildRequires:  desktop-file-utils
BuildRequires:  systemd-rpm-macros
BuildRequires:  pkgconfig(dbus-1)
BuildRequires:  pkgconfig(gstreamer-1.0)
BuildRequires:  pkgconfig(gstreamer-gl-1.0)
BuildRequires:  pkgconfig(gstreamer-sdp-1.0)
BuildRequires:  pkgconfig(gstreamer-video-1.0)
BuildRequires:  pkgconfig(gstreamer-webrtc-1.0)
BuildRequires:  pkgconfig(gtk4) >= 4.18
BuildRequires:  pkgconfig(libadwaita-1) >= 1.7
BuildRequires:  pkgconfig(wayland-client)
%if %{with check}
BuildRequires:  gstreamer1-plugins-bad-free
BuildRequires:  gstreamer1-plugins-base
BuildRequires:  gstreamer1-plugins-good
BuildRequires:  libnice-gstreamer1
%endif

# Programs and GStreamer plugins found at run time, which rpm can't see in the binaries.
Requires:       avahi
Requires:       avahi-tools
Requires:       gstreamer1-plugins-bad-free%{?_isa}
Requires:       gstreamer1-plugins-base%{?_isa}
Requires:       gstreamer1-plugins-good%{?_isa}
Requires:       hicolor-icon-theme
Requires:       libnice-gstreamer1%{?_isa}
# Bluetooth wake and phone audio
Recommends:     bluez
Recommends:     pulseaudio-utils
# Browsing the phone's files
Recommends:     fuse3
# Software H.264 decoding, with an FFmpeg that has the codec (RPM Fusion)
Recommends:     gstreamer1-plugin-libav%{?_isa}
# Notifications from the command line and the display helper
Recommends:     libnotify
# Hotspot tile
Recommends:     NetworkManager
# Screen capture for the phone as a display, webcam fallback
Recommends:     pipewire-gstreamer%{?_isa}
# Clipboard sync
Recommends:     wl-clipboard
# Software H.264 encoding for the phone as a display (RPM Fusion)
Suggests:       gstreamer1-plugins-ugly%{?_isa}
# Input on wlroots compositors
Suggests:       libxkbcommon-utils
# Quick-reply window
Suggests:       quickshell

%description
Connects a Linux PC to a Motorola phone running the unmodified Smart Connect
app: notifications with replies, clipboard and file transfer, screen mirroring
and app streaming, the phone as a display, webcam or storage, and Cross Control.
It has a background service for each user (smartconnectd), a GTK app and a panel
plugin for Noctalia Shell.

This project is not affiliated with Motorola or Lenovo.

%prep
%autosetup

%build
cargo build --locked --release --workspace

%install
rel="${CARGO_TARGET_DIR:-target}/release"
for bin in smartconnectd smartconnect-{mirror,crosscontrol,display,webcam,files,fex,gui}; do
  install -Dpsm755 "$rel/$bin" "%{buildroot}%{_bindir}/$bin"
done

# The unit in the sources runs ~/.local/bin/smartconnectd.
install -d %{buildroot}%{_userunitdir}
sed -e 's|%%h/\.local/bin/|%{_bindir}/|' -e 's|%%h/\.local/share/doc/%{name}/|%{_pkgdocdir}/|' \
  packaging/systemd/smartconnectd.service >%{buildroot}%{_userunitdir}/smartconnectd.service
chmod 644 %{buildroot}%{_userunitdir}/smartconnectd.service

# Absolute paths in Exec=, as install.sh writes them: KWin trusts the display helper by its path.
apps=%{buildroot}%{_datadir}/applications
menus=%{buildroot}%{_datadir}/kio/servicemenus
scripts=%{buildroot}%{_datadir}/%{name}/nautilus-scripts
install -Dpm644 -t "$apps" packaging/dev.smartconnect.{Linux,Display,SendToPhone}.desktop
# KDE runs a service menu only when it is executable.
install -Dpm755 -t "$menus" packaging/file-managers/dev.smartconnect.send-to-phone.desktop
install -Dpm755 "packaging/file-managers/Send to phone" "$scripts/Send to phone"
sed -i 's|^Exec=smartconnect|Exec=%{_bindir}/smartconnect|' "$apps"/*.desktop "$menus"/*.desktop

install -Dpm644 -t %{buildroot}%{_datadir}/icons/hicolor/scalable/apps packaging/dev.smartconnect.Linux.svg
install -Dpm644 packaging/README.md %{buildroot}%{_pkgdocdir}/README.md

# Noctalia looks for plugins per user; the README says how to copy this one.
install -d %{buildroot}%{plugin_dir}
cp -R noctalia-plugin/smart-connect/. %{buildroot}%{plugin_dir}/
find %{buildroot}%{plugin_dir} -type f -exec chmod 644 {} +

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/*.desktop
%if %{with check}
cargo test --locked --release --workspace
%endif

%post
%systemd_user_post smartconnectd.service

%preun
%systemd_user_preun smartconnectd.service

%postun
%systemd_user_postun_with_restart smartconnectd.service

%files
%license LICENSE
%dir %{_pkgdocdir}
%doc %{_pkgdocdir}/README.md
%{_bindir}/smartconnectd
%{_bindir}/smartconnect-crosscontrol
%{_bindir}/smartconnect-display
%{_bindir}/smartconnect-fex
%{_bindir}/smartconnect-files
%{_bindir}/smartconnect-gui
%{_bindir}/smartconnect-mirror
%{_bindir}/smartconnect-webcam
%{_userunitdir}/smartconnectd.service
%{_datadir}/applications/dev.smartconnect.*.desktop
%{_datadir}/icons/hicolor/scalable/apps/dev.smartconnect.Linux.svg
%dir %{_datadir}/kio
%dir %{_datadir}/kio/servicemenus
%{_datadir}/kio/servicemenus/dev.smartconnect.send-to-phone.desktop
%{_datadir}/%{name}/
