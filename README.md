# LumenCtrl for Linux phones

A native GTK4/libadwaita version of [LumenCtrl](https://github.com/VoidedKN0X/LumenCtrl), the
private, offline photo and video editor, for Linux phones (postmarketOS/Alpine, Phosh). Written
in Rust: the develop shader runs on the phone's GPU through OpenGL ES 3, the AI models run on a
small built-in TensorFlow Lite interpreter, and video goes through GStreamer. No Android runtime,
no emulation, and it never goes online.

Every change is non-destructive: the original stays untouched in LumenCtrl's private storage and
your edit is a small settings file beside it. A library exported on Android imports here and the
other way round, and so do settings files.

## Install on your phone (postmarketOS / Alpine, aarch64)

Download `LumenCtrl-Linux-<version>-aarch64-alpine.tar.gz` from the
[latest release](https://github.com/VoidedKN0X/LumenCtrl-Linux/releases/latest), then on the phone:

```sh
sudo apk add gtk4.0 libadwaita gnome-keyring \
  gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugins-ugly gst-libav \
  libwebp libheif gvfs-gphoto2 gvfs-mtp xdg-desktop-portal-gtk
tar xzf LumenCtrl-Linux-*-aarch64-alpine.tar.gz && cd LumenCtrl-Linux-*-aarch64-alpine
sh install.sh
```

What the packages are for: GTK 4 and libadwaita draw the app; gnome-keyring keeps the app lock's
key; GStreamer (base, good, bad, ugly and libav) decodes and encodes video (H.264 with x264, AAC,
MP4); libwebp and libheif (with its HEVC and AV1 encoders) write WebP, HEIC and AVIF; gvfs-gphoto2
and gvfs-mtp reach cameras over USB; the desktop portal shows the file chooser and the "Open with"
chooser. Optional: `fprintd` for fingerprint unlock, and a camera app (Snapshot or Megapixels) for
the camera button. Formats whose library is missing are simply not offered.

## Features

Everything LumenCtrl for Android does, on a Linux phone:

- **Works fully offline.** LumenCtrl never goes online: no account, no sign-in, no cloud, no telemetry
- **Non-destructive:** undo and redo, a named history, saved versions, hold to compare with the original, reset at any time
- **Edit tools:** Light (exposure, contrast, highlights, shadows, whites, blacks, on-device Auto, live histogram); Curve (parametric plus RGB, red, green and blue point curves); Color (temperature, tint, vibrance, saturation, white-balance eyedropper); Mixer (hue, saturation and luminance for 8 bands); Grading (shadows, midtones, highlights, global, blending, balance); Effects (texture, clarity, dehaze, fade, vignette, grain, glow); Detail (AI Denoise, sharpening, noise reduction); Optics (distortion, lens vignetting, chromatic aberration, purple and green defringe); Blur (lens blur, radial or tilt-shift, tap to set the focus)
- **Masks:** linear, radial, luminance range and color range, each with 10 local sliders
- **Offline AI masks:** Subject, Background, People, Face skin, Body skin, Hair, Clothes or Sky with one tap, worked out on the phone
- **Offline AI Denoise:** Quality or Fast, once per photo; an Amount slider blends it in live
- **Heal and clone** spots, with the source picked for you
- **Object removal:** brush over something and LumenCtrl fills it in from the rest of the photo, without any AI model
- **Text and drawing** layers that stay editable and are drawn into exports, thumbnails and slideshows
- **Crop:** aspect locks, rotate, flip, auto-straighten, vertical and horizontal perspective
- **Presets:** 12 looks with an amount slider, your own presets from any edit, copy and paste an edit onto other photos (also onto a whole selection in the library)
- **LUTs:** import 3D LUTs (`.cube`, up to 96³) and blend them in, on photos and videos
- **HDR:** edit in HDR with an HDR limit, highlight boost and separate SDR highlights; see which parts go brighter than SDR white; export Ultra HDR JPEGs; merge 2 to 7 bracketed shots into one HDR photo
- **Video:** the same looks, plus trim, mute and speed (0.5×, 1×, 2×); crop with a draggable frame, rotate and flip; music (mixed with the clip's sound or on its own, with volume and fade-out); make a reel from several clips; export at 720p, 1080p or 4K
- **Library:** search (name, camera, date), filters (All, Picks, Rejected, Edited, Unedited, ★ 3+), sort (Newest, Oldest, Recently added), star ratings, pick and reject flags, albums (create, rename, delete, add to, remove from), slideshow (2, 4 or 8 seconds) and collage (layouts, shapes, background, spacing, corners)
- **Import:** pick photos and videos with the file chooser, take a photo with the phone's camera app (LumenCtrl offers what it saved when you come back), "Open with" or `lumenctrl <files>` from any app (opens the first in the editor), or **straight from a camera over USB** (PTP/MTP), with photos you already have left unselected; LumenCtrl offers the import when a camera is plugged in
- **Export:** JPEG, PNG, WebP, HEIC or AVIF, quality and long edge; metadata policy (keep without location, keep all, strip all); optional watermark and edit record; Ultra HDR; save to Pictures/Lumen and Videos/Lumen, or share through the "Open with" chooser; one photo or a batch
- **Library export and import:** the whole library (originals, edits, versions, ratings, flags, albums, AI masks, denoised copies, removals, music, your presets and LUTs) in one ZIP file; importing adds only what's missing and never replaces or deletes anything
- **Settings export and import:** privacy switches, accent and export defaults in a small file; importing shows every change first, never touches the app lock and can only make privacy stricter
- **App lock** with an app PIN and optional fingerprint (fprintd), and a "Lock again" timer, the same as every Ctrl app
- **In your language:** English, Dutch, French and German, following the phone's language
- **Ctrl Tonal look** (LumenCtrl 0.12 for Android): every screen built from deep tones of one colour family (soft light ones in light mode), from the phone's accent colour with **Colour from wallpaper** (on by default) or from the chosen accent; 28px cards without outlines, fully rounded controls filled with a soft tone, see-through floating pill bars (blurring the photos under them in the library and camera import) whose active tool is a soft accent pill, the "LUMEN/CTRL" wordmark, system fonts only. System, Light, Dark or Black, four accent colours, phone portrait first, works with a mouse too

## Bundled AI models

| Used for | File | From | Licence |
| --- | --- | --- | --- |
| AI masks: Subject, Background, People | `deeplab_v3.tflite` (2.7 MB) | Google MediaPipe | Apache 2.0 |
| AI masks: Face skin, Body skin, Hair, Clothes | `selfie_multiclass.tflite` (16.4 MB) | Google MediaPipe | Apache 2.0 |
| AI Denoise, Quality | `nafnet_rgb_large.tflite` (4.7 MB) | [Raspberry Pi AI_denoise](https://github.com/raspberrypi/AI_denoise) | BSD-2-Clause ([licence](data/models/AI_denoise_LICENSE.txt)) |
| AI Denoise, Fast | `unet_rgb_fast.tflite` (0.7 MB) | [Raspberry Pi AI_denoise](https://github.com/raspberrypi/AI_denoise) | BSD-2-Clause ([licence](data/models/AI_denoise_LICENSE.txt)) |

The models run on the phone's CPU; nothing is downloaded. LumenCtrl looks for them in
`../share/lumenctrl/models` or `models/` next to the binary, `~/.local/share/lumenctrl-models`, or
`/usr/share/lumenctrl/models`.

## Build

```sh
scripts/make-sysroot.sh                          # once: the phone's libraries (Alpine aarch64)
scripts/build-phone.sh --release                 # cross-build for the phone
scripts/make-release.sh                          # the release tarball
PHONE=user@172.16.42.1 scripts/install-phone.sh  # build and install into the phone's ~/.local
LUMENCTRL_DATA=/tmp/lumen-test cargo run         # run on this computer, with a test library
cargo test                                       # the unit tests
```

`LUMENCTRL_TEST=1` runs a separate test instance (its own app ID and keyring items; point `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_CACHE_HOME` at a temporary folder too). For checking a screen directly: `LUMENCTRL_PAGE=settings|camera|slideshow|collage|export|reel`. `LUMENCTRL_TEST_FRAMES=12` (test instances) scrolls the library for 4 s after 12 s and prints the frame times (`CTRL_BLUR=0` turns the bars' blur off, `CTRL_BLUR_RADIUS=20` sets its radius).

## Licence

GPL-3.0-only, like LumenCtrl. The AI models keep their own licences (see the table above).

## What can't exist on Phosh

**Hide in screenshots** and **Hide in recent apps**: Wayland compositors give apps no way to keep
their window out of screenshots or the app switcher, so the two switches are kept (and travel in
settings files) but have no effect. **Android's share sheet** doesn't exist: Share renders the file
and opens the "Open with" app chooser instead (several files open in their folder). **The camera
writing straight into LumenCtrl** (Android's capture intent): Linux camera apps save into Pictures
or Videos themselves, so LumenCtrl offers to import what appeared there. **Opening by itself when a
USB camera is plugged in** needs Android's USB intents; LumenCtrl offers the import while it runs.
**The phone's screen lock for "Forgot PIN?"**: there is no API for apps to ask for it, so the reset
is confirmed in the app. **Per-app language** is an Android setting; LumenCtrl follows the phone's
language. **Seeing HDR on an HDR screen**: GTK on Phosh has no HDR output and the phone's panel is shown as
SDR, so the editor offers the HDR visualisation instead; Ultra HDR export is unchanged. **Shake to
preview a random look** uses the accelerometer through the kernel's IIO interface when it is readable,
otherwise three quick orientation changes from iio-sensor-proxy. **Themed (monochrome) app
icons** don't exist on Phosh: the icon is the Android one on its dark tile.
