#!/usr/bin/env bash
#
# Build the FlClash RS release binaries and package them as a Debian (.deb)
# package that installs without the source checkout:
#
#   /usr/bin/flclash-rs                        – the application
#   /usr/lib/flclash-rs/concord                – bundled Concord core
#   /usr/lib/flclash-rs/flclash-rs-helper      – privileged helper (TUN, systemd service)
#   /usr/share/flclash-rs/{data,fonts,images}  – GEO databases, font, icon
#   /usr/share/applications/flclash-rs.desktop – desktop entry
#   /usr/share/icons/hicolor/<size>/apps/flclash-rs.png
#   /usr/share/doc/flclash-rs/{README.md,copyright}
#
# Usage:
#   packaging/build-deb.sh                # build everything (app + core) and package
#   SKIP_BUILD=1 packaging/build-deb.sh   # reuse target/release binaries
#   CONCORD_BIN=/path/to/concord packaging/build-deb.sh
#
# Environment:
#   CONCORD_DIR    Concord checkout (default: ../FlClash/concord next to this repo)
#   CONCORD_BIN    Prebuilt Concord core to bundle (skips the core build)
#   SKIP_BUILD=1   Do not run cargo; use existing release artifacts
#   ARCH           Debian architecture (default: dpkg --print-architecture)
#   MAINTAINER     Maintainer field (default: FlClash RS <flclash-rs@localhost>)
#
# Also honoured when the script builds the core itself:
#   CONCORD_CARGO_FLAGS  extra arguments passed to the Concord cargo build
#   (e.g. CONCORD_CARGO_FLAGS="--config profile.release.lto=\"thin\"").
#   The standard release profile (fat LTO, codegen-units=1) is slow; this
#   environment built the shipped package with:
#     CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
#     CARGO_PROFILE_RELEASE_OPT_LEVEL=2 packaging/build-deb.sh
#
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if ! command -v cargo >/dev/null 2>&1; then
    export PATH="${HOME}/.cargo/bin:${PATH}"
fi
for tool in cargo dpkg-deb objdump; do
    command -v "$tool" >/dev/null 2>&1 || {
        echo "error: required tool '$tool' not found" >&2
        exit 1
    }
done

PKG=flclash-rs
VERSION="$(awk -F'"' '/^version = /{print $2; exit}' Cargo.toml)"
ARCH="${ARCH:-$(dpkg --print-architecture)}"
MAINTAINER="${MAINTAINER:-FlClash RS <flclash-rs@localhost>}"
DIST="$ROOT/dist"
STAGE="$DIST/stage-${ARCH}"
DEB="$DIST/${PKG}_${VERSION}_${ARCH}.deb"

echo "==> FlClash RS ${VERSION} (${ARCH})"

# --- 1. release binaries -----------------------------------------------------
if [ "${SKIP_BUILD:-0}" != "1" ]; then
    echo "==> building flclash-rs (release)"
    cargo build --release -p flclash --bin flclash-rs
fi
APP_BIN="$ROOT/target/release/flclash-rs"
[ -x "$APP_BIN" ] || { echo "error: $APP_BIN missing (run without SKIP_BUILD=1)" >&2; exit 1; }

if [ -n "${CONCORD_BIN:-}" ]; then
    :
else
    CONCORD_DIR="${CONCORD_DIR:-$ROOT/../FlClash/concord}"
    [ -f "$CONCORD_DIR/Cargo.toml" ] || {
        echo "error: Concord checkout not found at $CONCORD_DIR (set CONCORD_DIR or CONCORD_BIN)" >&2
        exit 1
    }
    if [ "${SKIP_BUILD:-0}" != "1" ]; then
        echo "==> building concord core (release, this can take a while)"
        # shellcheck disable=SC2086
        ( cd "$CONCORD_DIR" && cargo build --release -p concord-desktop --bin concord ${CONCORD_CARGO_FLAGS:-} )
    fi
    CONCORD_BIN="$CONCORD_DIR/target/release/concord"
fi
[ -x "$CONCORD_BIN" ] || { echo "error: Concord core binary not found: $CONCORD_BIN" >&2; exit 1; }
echo "    app:    $APP_BIN ($(du -h "$APP_BIN" | cut -f1))"
echo "    core:   $CONCORD_BIN ($(du -h "$CONCORD_BIN" | cut -f1))"

# The helper pins the bundled core by SHA-256; rebuild it whenever the package
# is built from source so the pin always matches the core being shipped.
CORE_SHA="$(sha256sum "$CONCORD_BIN" | awk '{print $1}')"
HELPER_BIN="$ROOT/target/release/flclash-rs-helper"
if [ "${SKIP_BUILD:-0}" != "1" ]; then
    echo "==> building flclash-rs-helper (release, core sha ${CORE_SHA:0:12}…)"
    FLCLASH_RS_CORE_SHA256="$CORE_SHA" cargo build --release -p flclash-helper --bin flclash-rs-helper
fi
[ -x "$HELPER_BIN" ] || { echo "error: $HELPER_BIN missing (run without SKIP_BUILD=1)" >&2; exit 1; }
echo "    helper: $HELPER_BIN ($(du -h "$HELPER_BIN" | cut -f1))"

# --- 2. stage the package tree ----------------------------------------------
rm -rf "$STAGE"
mkdir -p "$STAGE/DEBIAN" \
    "$STAGE/usr/bin" \
    "$STAGE/usr/lib/$PKG" \
    "$STAGE/usr/share/$PKG" \
    "$STAGE/usr/share/applications" \
    "$STAGE/usr/share/doc/$PKG" \
    "$STAGE/usr/share/icons/hicolor/128x128/apps" \
    "$STAGE/usr/share/icons/hicolor/256x256/apps" \
    "$STAGE/usr/share/icons/hicolor/512x512/apps"

install -m 0755 "$APP_BIN" "$STAGE/usr/bin/$PKG"
install -m 0755 "$CONCORD_BIN" "$STAGE/usr/lib/$PKG/concord"
install -m 0755 "$HELPER_BIN" "$STAGE/usr/lib/$PKG/flclash-rs-helper"
cp -a assets/data assets/fonts assets/images "$STAGE/usr/share/$PKG/"
install -m 0644 packaging/deb/flclash-rs.desktop "$STAGE/usr/share/applications/flclash-rs.desktop"
install -m 0644 packaging/deb/copyright "$STAGE/usr/share/doc/$PKG/copyright"
install -m 0644 README.md "$STAGE/usr/share/doc/$PKG/README.md"
install -m 0755 packaging/deb/postinst "$STAGE/DEBIAN/postinst"
install -m 0755 packaging/deb/postrm "$STAGE/DEBIAN/postrm"

# Tint the application icon into the hicolor theme at three sizes.
python3 - "$ROOT/assets/images/icon.png" "$STAGE/usr/share/icons/hicolor" <<'PY'
import sys
from pathlib import Path

src, icons = Path(sys.argv[1]), Path(sys.argv[2])
try:
    from PIL import Image
except Exception as exc:  # pragma: no cover - fallback path
    print(f"warning: Pillow unavailable ({exc}); installing the icon at 512x512 only", file=sys.stderr)
    dest = icons / "512x512" / "apps" / "flclash-rs.png"
    dest.write_bytes(src.read_bytes())
    sys.exit(0)

img = Image.open(src).convert("RGBA")
for size in (128, 256, 512):
    out = icons / f"{size}x{size}" / "apps" / "flclash-rs.png"
    img.resize((size, size), Image.LANCZOS).save(out, optimize=True)
PY

# --- 3. control file ---------------------------------------------------------
# Normalise permissions: 0755 directories and executables, 0644 everything else.
find "$STAGE" -type d -exec chmod 0755 {} +
find "$STAGE/usr" -type f ! -perm -u+x -exec chmod 0644 {} +
chmod 0755 "$STAGE/usr/bin/$PKG" "$STAGE/usr/lib/$PKG/concord" "$STAGE/usr/lib/$PKG/flclash-rs-helper"

if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$STAGE/usr/share/applications/flclash-rs.desktop"
fi

GLIBC_MIN="$(objdump -T "$APP_BIN" "$CONCORD_BIN" "$HELPER_BIN" 2>/dev/null \
    | grep -o 'GLIBC_[0-9][0-9.]*' | sort -Vu | tail -1 | sed 's/^GLIBC_//')"
GLIBC_MIN="${GLIBC_MIN:-2.39}"
INSTALLED_SIZE="$(du -sk "$STAGE/usr" | awk '{print $1}')"

cat > "$STAGE/DEBIAN/control" <<EOF
Package: $PKG
Version: $VERSION
Section: net
Priority: optional
Architecture: $ARCH
Depends: libc6 (>= $GLIBC_MIN), libgcc-s1
Recommends: pkexec, systemd
Installed-Size: $INSTALLED_SIZE
Maintainer: $MAINTAINER
Homepage: https://github.com/concord-net/FlClash
Description: FlClash RS - modern proxy client (Rust rewrite of FlClash)
 A Rust rewrite of the FlClash desktop proxy client: an egui interface, its
 own Concord engine orchestration over IPC, one-click import from an existing
 FlClash installation, subscription auto-update, system proxy / autostart /
 tray integration, and TUN mode through the bundled privileged helper
 (flclash-rs-helper): install its systemd service from the TUN settings page
 (pkexec/sudo) or with \`sudo flclash-rs-helper install\`.
 .
 This package bundles the Concord core executable (/usr/lib/flclash-rs/concord),
 the GEO databases, fonts and icons, so it runs without a source checkout.
EOF
chmod 0644 "$STAGE/DEBIAN/control"
chmod 0755 "$STAGE/DEBIAN"

# --- 4. build the .deb -------------------------------------------------------
mkdir -p "$DIST"
rm -f "$DEB"
dpkg-deb --build --root-owner-group "$STAGE" "$DEB" >/dev/null
rm -rf "$STAGE"

echo "==> built $DEB ($(du -h "$DEB" | cut -f1))"
sha256sum "$DEB"
