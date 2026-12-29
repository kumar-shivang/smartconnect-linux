#!/usr/bin/env bash
# Builds RPM packages of this checkout, uncommitted changes included, into dist/.
#
#   ./build-rpm.sh                    # here if the build dependencies are installed, else in a container
#   ./build-rpm.sh --container        # in a Fedora container (Podman or Docker)
#   sudo dnf install ./dist/smartconnect-linux-<version>-*.rpm
#
# See docs/installation.md#rpm-package.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: ./build-rpm.sh [options]

Builds the binary and source RPMs of this checkout into dist/.

  --container        build in a Fedora container, with Podman or Docker (DOCKER=<program> chooses)
  --native           build here; rpmbuild lists the build dependencies that are missing
  --fedora VERSION   Fedora release of the container (default: this system's, or the newest one)
  --no-check         skip the test suite
  -h, --help         show this help

Without --container or --native it builds here when the build dependencies are installed, and in a
container otherwise. Crates and build output are kept for the next build: in dist/rpmbuild, or in the
container volume smartconnect-rpm-cache.
EOF
}

die() { printf 'build-rpm.sh: %s\n' "$*" >&2; exit 1; }
say() { printf '==> %s\n' "$*"; }

root="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
name=smartconnect-linux
spec="$root/packaging/rpm/$name.spec"
topdir="$root/dist/rpmbuild"
mode=auto fedora="" rpm_args=()

while [ $# -gt 0 ]; do
  case "$1" in
    --container) mode=container ;;
    --native) mode=native ;;
    --fedora) [ $# -ge 2 ] || die "--fedora needs a version"; fedora="$2"; shift ;;
    --no-check) rpm_args+=(--without check) ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; die "unknown option: $1" ;;
  esac
  shift
done

version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -n1)"
grep -qE "^Version: +${version//./\\.}\$" "$spec" || die "Version in ${spec#"$root"/} is not $version, the one in Cargo.toml"
command -v git >/dev/null || die "git is needed to list the source files"

can_build_here() {
  command -v rpmbuild >/dev/null && command -v rpmspec >/dev/null || return 1
  local deps
  mapfile -t deps < <(rpmspec -q --buildrequires "${rpm_args[@]}" "$spec")
  [ "${#deps[@]}" -gt 0 ] && rpm -q --whatprovides "${deps[@]%% *}" >/dev/null 2>&1
}
if [ "$mode" = auto ]; then
  if can_build_here; then mode=native; else mode=container; fi
fi

say "Packing the sources of $name $version"
mkdir -p "$topdir"/{SOURCES,SPECS}
# What git tracks plus new files it doesn't ignore, as they are in the working tree.
git -C "$root" ls-files -z --cached --others --exclude-standard |
  while IFS= read -r -d '' f; do
    if [ -e "$root/$f" ] || [ -L "$root/$f" ]; then printf '%s\0' "$f"; fi
  done |
  tar -C "$root" --null --no-recursion -T - --owner=0 --group=0 --transform "s,^,$name-$version/,S" \
    -czf "$topdir/SOURCES/$name-$version.tar.gz"
cp "$spec" "$topdir/SPECS/"
rm -rf "$topdir/RPMS" "$topdir/SRPMS"

if [ "$mode" = native ]; then
  say "Building here"
  CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$topdir/target}" \
    rpmbuild -ba --define "_topdir $topdir" "${rpm_args[@]}" "$topdir/SPECS/$name.spec"
else
  engine="${DOCKER:-}"
  if [ -z "$engine" ]; then
    engine="$(command -v podman || command -v docker)" || die "building in a container needs Podman or Docker; or install the build dependencies: sudo dnf builddep ${spec#"$root"/}"
  fi
  if [ -z "$fedora" ]; then
    fedora="$(. /etc/os-release 2>/dev/null; [ "${ID:-}" = fedora ] && printf '%s' "${VERSION_ID:-}" || true)"
    fedora="${fedora:-latest}"
  fi
  image="localhost/smartconnect-rpm-builder:$fedora"
  say "Preparing the Fedora $fedora build image"
  # Only the spec goes into the image, so it is rebuilt when the dependencies may have changed.
  "$engine" build -t "$image" -f - "$topdir/SPECS" <<EOF
FROM registry.fedoraproject.org/fedora:$fedora
COPY $name.spec /tmp/
RUN dnf -y install rpm-build 'dnf-command(builddep)' && dnf -y builddep /tmp/$name.spec && dnf clean all
EOF
  say "Building in the container"
  # Rootless Podman maps root to you; Docker leaves root-owned files, hence the chown.
  "$engine" run --rm --security-opt label=disable \
    -v "$topdir:/rpmbuild" -v smartconnect-rpm-cache:/cache \
    -e CARGO_HOME=/cache/cargo -e "CARGO_TARGET_DIR=/cache/target-$fedora" -e "OWNER=$(stat -c %u:%g "$topdir")" \
    "$image" sh -c '
      status=0
      rpmbuild -ba --define "_topdir /rpmbuild" "$@" || status=$?
      if [ "$(stat -c %u /rpmbuild)" != 0 ]; then chown -R "$OWNER" /rpmbuild; fi
      exit $status' sh "${rpm_args[@]}" "/rpmbuild/SPECS/$name.spec"
fi

mapfile -t built < <(find "$topdir/RPMS" "$topdir/SRPMS" -name '*.rpm')
[ "${#built[@]}" -gt 0 ] || die "rpmbuild left no packages in ${topdir#"$root"/}"
say "Done"
for f in "${built[@]}"; do
  mv -f "$f" "$root/dist/"
  printf '    dist/%s\n' "${f##*/}"
done
