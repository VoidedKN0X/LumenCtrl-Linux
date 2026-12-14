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
