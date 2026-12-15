# LumenCtrl for Linux phones: development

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

## Test builds

Everything above that reads `LUMENCTRL_…` or `CTRL_BLUR…` variables (test instances, opening
screens, the frame test, filling in forms) only exists in builds with the `testhooks` cargo feature, which
is off by default and never used by `scripts/make-release.sh`:

```sh
scripts/build-phone.sh --release --features testhooks
cargo test --features testhooks
```

Release builds contain none of it (`strings lumenctrl | grep -i LUMENCTRL_` finds nothing).

### Long runs and large text (test builds)

`LUMENCTRL_TEST_SOAK=5` goes back to the first screen and opens the next screen every 5 s, round and round
(`LUMENCTRL_TEST_SOAK_ONLY=a,b` only those steps; `blank` is a plain page to compare with), to watch memory,
threads and file descriptors over 10 minutes. `LUMENCTRL_TEST_FONT=1.25` or `CTRL_FONT_SCALE=1.25` scales text
like the system's text size and prints `TEST overflow` lines for anything wider than the window.
`CTRL_TEST_RELEASE=1` reports whether closed screens are freed (release.rs; `=0` keeps their handlers).
`CTRL_BLUR_TRACK=0` makes the bar blur again on every change (blurbar.rs v5 trackers off).
Run these in a private headless phoc (WLR_BACKENDS=headless, temp HOME/XDG, private D-Bus, throwaway keyring).

## Releases

Releases are built by GitHub Actions, not on the PC (`.github/workflows/ci.yml`): bump `version` in
`Cargo.toml`, write the release note as the commit message's body, push to main. The tests run first;
then `scripts/make-release.sh` builds the tarball natively on aarch64 in Alpine edge, and the release is
published with the tarball, its SHA-256 and a build attestation.
