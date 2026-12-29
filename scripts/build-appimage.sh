#!/usr/bin/env bash
set -e

# Builds a single-file AppImage from a compiled ouch binary.
# Usage: build-appimage.sh <binary> <arch:x86_64|aarch64> <output>

BINARY="$1"
APPIMAGE_ARCH="$2"
OUTPUT="$3"

if [ -z "$BINARY" ] || [ -z "$APPIMAGE_ARCH" ] || [ -z "$OUTPUT" ]; then
    echo "usage: build-appimage.sh <binary> <arch> <output>" >&2
    exit 1
fi

case "$APPIMAGE_ARCH" in
    x86_64) RUNTIME_SHA256="2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d" ;;
    aarch64) RUNTIME_SHA256="00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444" ;;
    *)
        echo "unsupported AppImage arch: $APPIMAGE_ARCH" >&2
        exit 1
        ;;
esac

APPIMAGETOOL_VERSION="1.9.0"
RUNTIME_VERSION="20251108"

WORKDIR="$(mktemp -d)"
trap 'rm -rf "$WORKDIR"' EXIT

APPDIR="$WORKDIR/ouch.AppDir"
mkdir -p "$APPDIR/usr/bin"

cp "$BINARY" "$APPDIR/usr/bin/ouch"
chmod +x "$APPDIR/usr/bin/ouch"

cat > "$APPDIR/ouch.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=ouch
Comment=A command-line utility for easily compressing and decompressing files and directories
Exec=ouch
Icon=ouch
Categories=Utility;
Terminal=true
EOF

# dummy 1x1 transparent PNG
base64 -d > "$APPDIR/ouch.png" <<'EOF'
iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAC0lEQVR4nGNgAAIAAAUAAeImBZsAAAAASUVORK5CYII=
EOF
ln -s ouch.png "$APPDIR/.DirIcon"

cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/ouch" "$@"
EOF
chmod +x "$APPDIR/AppRun"

# appimagetool runs on the build host, so download it for the host arch
case "$(uname -m)" in
    x86_64) TOOL_ARCH="x86_64" TOOL_SHA256="46fdd785094c7f6e545b61afcfb0f3d98d8eab243f644b4b17698c01d06083d1" ;;
    aarch64 | arm64) TOOL_ARCH="aarch64" TOOL_SHA256="04f45ea45b5aa07bb2b071aed9dbf7a5185d3953b11b47358c1311f11ea94a96" ;;
    *)
        echo "unsupported host arch for appimagetool: $(uname -m)" >&2
        exit 1
        ;;
esac

APPIMAGETOOL="$WORKDIR/appimagetool"
wget -q -O "$APPIMAGETOOL" \
    "https://github.com/AppImage/appimagetool/releases/download/${APPIMAGETOOL_VERSION}/appimagetool-${TOOL_ARCH}.AppImage"
# This tool runs in the job that signs the release
echo "$TOOL_SHA256  $APPIMAGETOOL" | sha256sum --check --quiet
chmod +x "$APPIMAGETOOL"

RUNTIME="$WORKDIR/runtime-$APPIMAGE_ARCH"
wget -q -O "$RUNTIME" \
    "https://github.com/AppImage/type2-runtime/releases/download/${RUNTIME_VERSION}/runtime-$APPIMAGE_ARCH"
echo "$RUNTIME_SHA256  $RUNTIME" | sha256sum --check --quiet

# no FUSE needed in CI; unset SOURCE_DATE_EPOCH or mksquashfs aborts (appimagetool sets its own timestamp)
env -u SOURCE_DATE_EPOCH \
    ARCH="$APPIMAGE_ARCH" APPIMAGE_EXTRACT_AND_RUN=1 "$APPIMAGETOOL" \
    --no-appstream \
    --runtime-file "$RUNTIME" \
    "$APPDIR" "$OUTPUT"

echo "Created $OUTPUT"
