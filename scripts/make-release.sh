#!/bin/sh
# Builds the phone release tarball: LumenCtrl-Linux-<version>-aarch64-alpine.tar.gz
# (lumenctrl, icon, desktop entry, install.sh).
set -eu
cd "$(dirname "$0")/.."
V=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
sh scripts/build-phone.sh --release
R=target/release-pkg/LumenCtrl-Linux-$V-aarch64-alpine
rm -rf "$R"; mkdir -p "$R"
cp target/aarch64-unknown-linux-musl/release/lumenctrl "$R/"
mkdir -p "$R/models"; cp data/models/* "$R/models/"
cp data/com.vknxworks.LumenCtrl.desktop data/com.vknxworks.LumenCtrl.metainfo.xml data/icons/com.vknxworks.LumenCtrl.png LICENSE "$R/"
cat > "$R/install.sh" <<'INST'
#!/bin/sh
# Installs LumenCtrl for the current user (no root). Run on the phone:  sh install.sh
# Needs: gtk4.0 libadwaita gnome-keyring gstreamer (+ plugins-base/good/bad, x264 or openh264, an AAC encoder)
#   sudo apk add gtk4.0 libadwaita gnome-keyring gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugins-ugly
# Optional: libwebp (WebP export), libheif with x265/aom (HEIC/AVIF export), gvfs-gphoto2 gvfs-mtp (USB camera import)
set -eu
cd "$(dirname "$0")"
mkdir -p ~/.local/bin ~/.local/share/applications ~/.local/share/icons/hicolor/256x256/apps
install -m 755 lumenctrl ~/.local/bin/
sed "s#^Exec=lumenctrl#Exec=$HOME/.local/bin/lumenctrl#" com.vknxworks.LumenCtrl.desktop > ~/.local/share/applications/com.vknxworks.LumenCtrl.desktop
install -m 644 com.vknxworks.LumenCtrl.png ~/.local/share/icons/hicolor/256x256/apps/
mkdir -p ~/.local/share/lumenctrl-models
install -m 644 models/* ~/.local/share/lumenctrl-models/
pkill -x lumenctrl 2>/dev/null || true
echo "LumenCtrl installed. Open it from the app grid."
INST
chmod +x "$R/install.sh"
tar -czf "$R.tar.gz" -C target/release-pkg "$(basename "$R")"
sha256sum "$R.tar.gz" | sed 's# .*/#  #' > "$R.tar.gz.sha256"
echo "$R.tar.gz"
