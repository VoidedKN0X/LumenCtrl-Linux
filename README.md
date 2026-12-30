# LumenCtrl for Linux phones

[![Tests](https://github.com/VoidedKN0X/LumenCtrl-Linux/actions/workflows/ci.yml/badge.svg?branch=main&event=push)](https://github.com/VoidedKN0X/LumenCtrl-Linux/actions/workflows/ci.yml) [![Latest release](https://img.shields.io/github/v/release/VoidedKN0X/LumenCtrl-Linux?label=release)](https://github.com/VoidedKN0X/LumenCtrl-Linux/releases/latest) [![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-blue)](LICENSE)

A native GTK4/libadwaita version of [LumenCtrl](https://github.com/VoidedKN0X/LumenCtrl), the
private, offline photo and video editor, for Linux phones (postmarketOS/Alpine, Phosh). Written
in Rust: the develop shader runs on the phone's GPU through OpenGL ES 3, the AI models run on a
small built-in TensorFlow Lite interpreter, and video goes through GStreamer. No Android runtime,
no emulation, and it never goes online.

Every change is non-destructive: the original stays untouched in LumenCtrl's private storage and
your edit is a small settings file beside it. A library exported on Android imports here and the
other way round, and so do settings files.

## Screenshots

<p><img src="data/screenshots/1-library.png" width="200" alt="The photo library"> <img src="data/screenshots/2-editor.png" width="200" alt="Non-destructive editing"> <img src="data/screenshots/3-collage.png" width="200" alt="Collages"></p>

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
- **Video:** the same looks, plus trim, mute and speed (0.5×, 1×, 2×); crop with a draggable frame, rotate and flip; music (mixed with the clip's sound or on its own, with volume and fade-out); make a reel from several clips; export at 720p, 1080p or 4K, at 30 fps or at the clip's own frame rate (up to 60)
- **Library:** search (name, camera, date), filters (All, Picks, Rejected, Edited, Unedited, ★ 3+), sort (Newest, Oldest, Recently added), star ratings, pick and reject flags, albums (create, rename, delete, add to, remove from), slideshow (2, 4 or 8 seconds) and collage (layouts, shapes, background, spacing, corners)
- **Import:** pick photos and videos with the file chooser (JPEG XL pictures can't be opened), take a photo with the phone's camera app (LumenCtrl offers what it saved when you come back), "Open with" or `lumenctrl <files>` from any app (opens the first in the editor), or **straight from a camera over USB** (PTP/MTP, with an [optional package](#optional-packages)), with photos you already have left unselected; LumenCtrl offers the import when a camera is plugged in
- **Export:** JPEG, PNG or WebP, and HEIC or AVIF with an [optional package](#optional-packages); quality and long edge; metadata policy (keep without location, keep all, strip all); optional watermark and edit record; Ultra HDR; save to Pictures/Lumen and Videos/Lumen, or share through the "Open with" chooser; one photo or a batch
- **Library export and import:** the whole library (originals, edits, versions, ratings, flags, albums, AI masks, denoised copies, removals, music, your presets and LUTs) in one file, encrypted with a password you choose (AES-256; without the password nobody can open it, not even you) or, if you insist, an ordinary ZIP; importing adds only what's missing and never replaces or deletes anything. Files from the Android app open here and the other way round
- **Settings export and import:** privacy switches, accent and export defaults in a small file; importing shows every change first, never touches the app lock and can only make privacy stricter
- **App lock** with an app PIN and optional fingerprint (fprintd), and a "Lock again" timer, the same as every Ctrl app
- **In your language:** English, Dutch, French and German, following the phone's language
- **Ctrl Tonal look** (as in LumenCtrl for Android): every screen built from deep tones of one colour family (soft light ones in light mode), from the phone's accent colour with **Colour from wallpaper** (on by default) or from the chosen accent; 28px cards without outlines, fully rounded controls filled with a soft tone, see-through floating pill bars (blurring the photos under them in the library and camera import) whose active tool is a soft accent pill, the "LUMEN/CTRL" wordmark, system fonts only. System, Light, Dark or Black, four accent colours, phone portrait first, works with a mouse too
- **Short vibrations** when you flip a switch or type your PIN; a firmer one when you hold a photo in the library and after a wrong PIN. They follow the phone's own feedback setting (feedbackd): on silent nothing vibrates. The app has no switch of its own for them.

## Install on your phone (postmarketOS / Alpine, aarch64)

**With apk (recommended).** Add the [Ctrl apk repository](https://github.com/VoidedKN0X/ctrl-apk) to the phone once (three commands, in its README), then:

```sh
sudo apk add lumenctrl
```

It installs in `/usr` with everything it needs (some extras are [optional packages](#optional-packages)), and updates with the rest of the system (`sudo apk upgrade`, or GNOME Software's updates).

**Or by hand, from a release:**

Download `LumenCtrl-Linux-<version>-aarch64-alpine.tar.gz` from the
[latest release](https://github.com/VoidedKN0X/LumenCtrl-Linux/releases/latest), then on the phone:

```sh
sudo apk add gtk4.0 libadwaita gnome-keyring \
  gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugins-ugly \
  libwebp xdg-desktop-portal-gtk
tar xzf LumenCtrl-Linux-*-aarch64-alpine.tar.gz && cd LumenCtrl-Linux-*-aarch64-alpine
sh install.sh
```

What the packages are for: GTK 4 and libadwaita draw the app; gnome-keyring keeps the app lock's
key; GStreamer (base, good, bad and ugly) decodes and encodes video (H.264 with x264, AAC, MP4);
libwebp writes WebP; the desktop portal shows the file chooser and the "Open with" chooser.

### Optional packages

They don't come with LumenCtrl, to keep it small, whichever way you install it. It works without them, and
says which one is missing where you would need it. Add only what you use, for example
`sudo apk add libheif-x265`, and start LumenCtrl again:

| Package | What it adds |
|---|---|
| `libheif-x265` | Saving photos as HEIC |
| `libheif-aom` | Saving photos as AVIF |
| `glycin-heif` | Opening HEIC and AVIF photos |
| `gvfs-gphoto2` | Import over USB from a camera in PTP mode |
| `gvfs-mtp` | Import over USB from a camera in MTP mode |
| `gst-libav` | Videos in older or rarer formats |
| `fprintd` | Unlocking with your fingerprint |
| `snapshot` or `megapixels` | A camera app for the camera button |

## Built by GitHub

**Built by GitHub, not on a personal computer.** Releases are built by [GitHub Actions](.github/workflows/ci.yml)
from the code in this repository, natively on aarch64 in Alpine edge, after the tests pass; the job that
builds has no secrets and the job that publishes runs none of the app's code.

**Check a download.** Compare `sha256sum LumenCtrl-Linux-<version>-aarch64-alpine.tar.gz` with the SHA-256 in
the release notes, and check where it was built with the [GitHub CLI](https://cli.github.com/):
`gh attestation verify LumenCtrl-Linux-<version>-aarch64-alpine.tar.gz -R VoidedKN0X/LumenCtrl-Linux --signer-workflow VoidedKN0X/ctrl-apk/.github/workflows/app-release.yml`
(the release workflow is shared by all Ctrl apps and lives in the Ctrl apk repository).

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

## Privacy

LumenCtrl never goes online: it has no network code, no server of its own and no analytics. The links on the You page open in your browser, only when you tap them.

## Security

Found a security problem? Please don't open a public issue: [report it privately](https://github.com/VoidedKN0X/LumenCtrl-Linux/security/advisories/new). [SECURITY.md](SECURITY.md) says what counts, which versions get fixes and how releases are built and protected.

## What can't exist on Phosh

**Hide in screenshots** and **Hide in recent apps**: Wayland compositors give apps no way to keep
their window out of screenshots or the app switcher, so the two switches are kept (and travel in
settings files) but have no effect. **Android's share sheet** doesn't exist: Share renders the file
and opens the "Open with" app chooser instead (several files open in their folder). **The camera
writing straight into LumenCtrl** (Android's capture intent): Linux camera apps save into Pictures
or Videos themselves, so LumenCtrl offers to import what appeared there. **Opening by itself when a
USB camera is plugged in** needs Android's USB intents; LumenCtrl offers the import while it runs.
**The phone's screen lock for "Forgot PIN?"**: there is no API for apps to ask for it, so the system asks for your phone's password instead. **Per-app language** is an Android setting; LumenCtrl follows the phone's
language. **Seeing HDR on an HDR screen**: GTK on Phosh has no HDR output and the phone's panel is shown as
SDR, so the editor offers the HDR visualisation instead; Ultra HDR export is unchanged. **Shake to
preview a random look** uses the accelerometer through the kernel's IIO interface when it is readable,
otherwise three quick orientation changes from iio-sensor-proxy. **Themed (monochrome) app
icons** don't exist on Phosh: the icon is the Android one on its dark tile.

## Build

Building from source, the tests and the test hooks: see [DEVELOPMENT.md](DEVELOPMENT.md).

## Support the project

LumenCtrl is free and open source. If it's useful to you, you can support development on [GitHub Sponsors](https://github.com/sponsors/VoidedKN0X). Bugs and ideas are welcome in the [issue tracker](https://github.com/VoidedKN0X/LumenCtrl-Linux/issues). Starring the repo helps too.

## The Ctrl series

Native apps for self-hosted services and everyday tools, all with the same design. Most of them exist for Android and for Linux phones (postmarketOS / Phosh). The Android apps install from their Releases page or the [CtrlF-Droid](https://github.com/VoidedKN0X/CtrlF-Droid) F-Droid repo, the Linux apps with apk from the [Ctrl apk repository](https://github.com/VoidedKN0X/ctrl-apk).

| App | What it's for | Android | Linux |
| --- | --- | --- | --- |
| AdCtrl | Control your AdGuard Home DNS server | [AdCtrl](https://github.com/VoidedKN0X/AdCtrl) | [AdCtrl-Linux](https://github.com/VoidedKN0X/AdCtrl-Linux) |
| ArrCtrl | Radarr, Sonarr, Prowlarr, Bazarr, qBittorrent, autobrr and Cleanuparr in one app | [ArrCtrl](https://github.com/VoidedKN0X/ArrCtrl) | [ArrCtrl-Linux](https://github.com/VoidedKN0X/ArrCtrl-Linux) |
| AskCtrl | Chat with Claude, OpenAI and your own AI servers, with your own keys | [AskCtrl](https://github.com/VoidedKN0X/AskCtrl) | [AskCtrl-Linux](https://github.com/VoidedKN0X/AskCtrl-Linux) |
| AuthCtrl | Offline two-factor authenticator with an encrypted vault | [AuthCtrl](https://github.com/VoidedKN0X/AuthCtrl) | [AuthCtrl-Linux](https://github.com/VoidedKN0X/AuthCtrl-Linux) |
| BeamCtrl | TV remote for phones with an IR blaster | [BeamCtrl](https://github.com/VoidedKN0X/BeamCtrl) | – |
| BinCtrl | Waste collection calendar for Belgium, with reminders | [BinCtrl](https://github.com/VoidedKN0X/BinCtrl) | [BinCtrl-Linux](https://github.com/VoidedKN0X/BinCtrl-Linux) |
| CallCtrl | Phone app: dialer, call history and in-call screen | [CallCtrl](https://github.com/VoidedKN0X/CallCtrl) | – |
| CameraCtrl | Private camera with RAW (DNG) on every lens | [CameraCtrl](https://github.com/VoidedKN0X/CameraCtrl) | [CameraCtrl-Linux](https://github.com/VoidedKN0X/CameraCtrl-Linux) |
| ChatCtrl | Matrix chat client for matrix.org and self-hosted Synapse | [ChatCtrl](https://github.com/VoidedKN0X/ChatCtrl) | [ChatCtrl-Linux](https://github.com/VoidedKN0X/ChatCtrl-Linux) |
| ClockCtrl | Alarms, timers, stopwatch and world clock | [ClockCtrl](https://github.com/VoidedKN0X/ClockCtrl) | [ClockCtrl-Linux](https://github.com/VoidedKN0X/ClockCtrl-Linux) |
| ContactCtrl | Contacts: browse, edit, import and export | [ContactCtrl](https://github.com/VoidedKN0X/ContactCtrl) | – |
| CordCtrl | Unofficial, native Discord client | [CordCtrl](https://github.com/VoidedKN0X/CordCtrl) | [CordCtrl-Linux](https://github.com/VoidedKN0X/CordCtrl-Linux) |
| CraftyCtrl | Manage Minecraft servers on Crafty Controller | [CraftyCtrl](https://github.com/VoidedKN0X/CraftyCtrl) | [CraftyCtrl-Linux](https://github.com/VoidedKN0X/CraftyCtrl-Linux) |
| DateCtrl | Calendar for the calendars on your phone and your accounts | [DateCtrl](https://github.com/VoidedKN0X/DateCtrl) | [DateCtrl-Linux](https://github.com/VoidedKN0X/DateCtrl-Linux) |
| DiagCtrl | Offline phone tests and reports | [DiagCtrl](https://github.com/VoidedKN0X/DiagCtrl) | – |
| DocCtrl | Private, offline viewer for PDFs, e-books and comics | [DocCtrl](https://github.com/VoidedKN0X/DocCtrl) | [DocCtrl-Linux](https://github.com/VoidedKN0X/DocCtrl-Linux) |
| FilesCtrl | File manager with NFS, SMB, SFTP, FTP and WebDAV | [FilesCtrl](https://github.com/VoidedKN0X/FilesCtrl) | [FilesCtrl-Linux](https://github.com/VoidedKN0X/FilesCtrl-Linux) |
| FluxCtrl | Native Fluxer chat client with voice and video calls | [FluxCtrl](https://github.com/VoidedKN0X/FluxCtrl) | [FluxCtrl-Linux](https://github.com/VoidedKN0X/FluxCtrl-Linux) |
| FrigateCtrl | Watch and review your Frigate NVR cameras | [FrigateCtrl](https://github.com/VoidedKN0X/FrigateCtrl) | [FrigateCtrl-Linux](https://github.com/VoidedKN0X/FrigateCtrl-Linux) |
| GalleryCtrl | Private, offline gallery with an encrypted vault | [GalleryCtrl](https://github.com/VoidedKN0X/GalleryCtrl) | [GalleryCtrl-Linux](https://github.com/VoidedKN0X/GalleryCtrl-Linux) |
| HomeCtrl | Native app for your Home Assistant | [HomeCtrl](https://github.com/VoidedKN0X/HomeCtrl) | [HomeCtrl-Linux](https://github.com/VoidedKN0X/HomeCtrl-Linux) |
| ImmichCtrl | Photos and backup for your Immich server | [ImmichCtrl](https://github.com/VoidedKN0X/ImmichCtrl) | [ImmichCtrl-Linux](https://github.com/VoidedKN0X/ImmichCtrl-Linux) |
| JellyCtrl | Movies, shows, music and Live TV from Jellyfin | [JellyCtrl](https://github.com/VoidedKN0X/JellyCtrl) | [JellyCtrl-Linux](https://github.com/VoidedKN0X/JellyCtrl-Linux) |
| LijnCtrl | Live De Lijn bus and tram departures | [LijnCtrl](https://github.com/VoidedKN0X/LijnCtrl) | [LijnCtrl-Linux](https://github.com/VoidedKN0X/LijnCtrl-Linux) |
| LinkCtrl | Connect your phone and computer (KDE Connect) | [LinkCtrl](https://github.com/VoidedKN0X/LinkCtrl) | [LinkCtrl-Linux](https://github.com/VoidedKN0X/LinkCtrl-Linux) |
| **LumenCtrl** (this app) | Private, offline photo and video editor | [LumenCtrl](https://github.com/VoidedKN0X/LumenCtrl) | [LumenCtrl-Linux](https://github.com/VoidedKN0X/LumenCtrl-Linux) |
| MailCtrl | Email for Gmail and Proton Mail | [MailCtrl](https://github.com/VoidedKN0X/MailCtrl) | [MailCtrl-Linux](https://github.com/VoidedKN0X/MailCtrl-Linux) |
| MapsCtrl | Private, offline maps and navigation | [MapsCtrl](https://github.com/VoidedKN0X/MapsCtrl) | [MapsCtrl-Linux](https://github.com/VoidedKN0X/MapsCtrl-Linux) |
| MemoCtrl | Notes on your Memos server | [MemoCtrl](https://github.com/VoidedKN0X/MemoCtrl) | [MemoCtrl-Linux](https://github.com/VoidedKN0X/MemoCtrl-Linux) |
| NaviCtrl | Music player for Navidrome servers | [NaviCtrl](https://github.com/VoidedKN0X/NaviCtrl) | [NaviCtrl-Linux](https://github.com/VoidedKN0X/NaviCtrl-Linux) |
| NtfyCtrl | Shared ntfy push service for the Ctrl apps, with topics and history | – | [NtfyCtrl-Linux](https://github.com/VoidedKN0X/NtfyCtrl-Linux) |
| PaperCtrl | Scan and browse documents on Paperless-ngx | [PaperCtrl](https://github.com/VoidedKN0X/PaperCtrl) | [PaperCtrl-Linux](https://github.com/VoidedKN0X/PaperCtrl-Linux) |
| PrintCtrl | Bambu Lab printers through Bambuddy, and Spoolman spools | [PrintCtrl](https://github.com/VoidedKN0X/PrintCtrl) | [PrintCtrl-Linux](https://github.com/VoidedKN0X/PrintCtrl-Linux) |
| ProxCtrl | Manage your Proxmox VE server | [ProxCtrl](https://github.com/VoidedKN0X/ProxCtrl) | [ProxCtrl-Linux](https://github.com/VoidedKN0X/ProxCtrl-Linux) |
| RecorderCtrl | Private, offline voice recorder | [RecorderCtrl](https://github.com/VoidedKN0X/RecorderCtrl) | [RecorderCtrl-Linux](https://github.com/VoidedKN0X/RecorderCtrl-Linux) |
| ReelCtrl | Video and music player for the files on your phone and network streams | [ReelCtrl](https://github.com/VoidedKN0X/ReelCtrl) | [ReelCtrl-Linux](https://github.com/VoidedKN0X/ReelCtrl-Linux) |
| RideCtrl | Offline maintenance, fuel and mod log for your vehicles | [RideCtrl](https://github.com/VoidedKN0X/RideCtrl) | [RideCtrl-Linux](https://github.com/VoidedKN0X/RideCtrl-Linux) |
| SeerrCtrl | Request movies and shows on Seerr / Jellyseerr | [SeerrCtrl](https://github.com/VoidedKN0X/SeerrCtrl) | [SeerrCtrl-Linux](https://github.com/VoidedKN0X/SeerrCtrl-Linux) |
| SendCtrl | Send files and text to nearby devices with LocalSend | [SendCtrl](https://github.com/VoidedKN0X/SendCtrl) | [SendCtrl-Linux](https://github.com/VoidedKN0X/SendCtrl-Linux) |
| ShutterCtrl | Remote control and photo transfer for Canon cameras | [ShutterCtrl](https://github.com/VoidedKN0X/ShutterCtrl) | – |
| SkyCtrl | Weather, air quality, pollen and warnings for your places | [SkyCtrl](https://github.com/VoidedKN0X/SkyCtrl) | [SkyCtrl-Linux](https://github.com/VoidedKN0X/SkyCtrl-Linux) |
| SoundCtrl | JBL headphones and speakers, without the account | [SoundCtrl](https://github.com/VoidedKN0X/SoundCtrl) | – |
| SumCtrl | Offline calculator, unit converter and work tools | [SumCtrl](https://github.com/VoidedKN0X/SumCtrl) | [SumCtrl-Linux](https://github.com/VoidedKN0X/SumCtrl-Linux) |
| SynapseCtrl | Administer your Matrix Synapse server | [SynapseCtrl](https://github.com/VoidedKN0X/SynapseCtrl) | [SynapseCtrl-Linux](https://github.com/VoidedKN0X/SynapseCtrl-Linux) |
| TalkCtrl | Cardo intercom settings, radio and updates | [TalkCtrl](https://github.com/VoidedKN0X/TalkCtrl) | – |
| TapoCtrl | Tapo plugs, bulbs and cameras on your home network | [TapoCtrl](https://github.com/VoidedKN0X/TapoCtrl) | [TapoCtrl-Linux](https://github.com/VoidedKN0X/TapoCtrl-Linux) |
| TextCtrl | Private SMS and MMS messaging | [TextCtrl](https://github.com/VoidedKN0X/TextCtrl) | – |
| TrueCtrl | Monitor and manage your TrueNAS server | [TrueCtrl](https://github.com/VoidedKN0X/TrueCtrl) | [TrueCtrl-Linux](https://github.com/VoidedKN0X/TrueCtrl-Linux) |
| TubeCtrl | YouTube without ads, with SponsorBlock, Return YouTube Dislike and DeArrow | [TubeCtrl](https://github.com/VoidedKN0X/TubeCtrl) | [TubeCtrl-Linux](https://github.com/VoidedKN0X/TubeCtrl-Linux) |
| VaultCtrl | Bitwarden and Vaultwarden password manager | [VaultCtrl](https://github.com/VoidedKN0X/VaultCtrl) | [VaultCtrl-Linux](https://github.com/VoidedKN0X/VaultCtrl-Linux) |
| WakeCtrl | Keep the screen awake, per app or while charging | [WakeCtrl](https://github.com/VoidedKN0X/WakeCtrl) | – |
| WrtCtrl | Manage your OpenWrt router | [WrtCtrl](https://github.com/VoidedKN0X/WrtCtrl) | [WrtCtrl-Linux](https://github.com/VoidedKN0X/WrtCtrl-Linux) |

## License

GPL-3.0-only, like LumenCtrl. The AI models keep their own licences (see the table above).
