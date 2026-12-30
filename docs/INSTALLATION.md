# Installation

> Yes, you also need `mpv` for sound. I must’ve fucking forgot to mention it the first time.

OPM targets Android (Termux) and Linux on `aarch64` or `x86_64`. Run `uname -m` to check yours.

Building from source is the way to get the 0.3.0 code described here. It needs Rust 1.85 or newer.

## Termux

```sh
pkg update
pkg install rust git clang
git clone https://github.com/Reingl/OPM.git
cd OPM
cargo build --release -p opm
install -m 755 target/release/opm "$PREFIX/bin/opm"
mkdir -p "$PREFIX/share/opm"
cp -r assets/audio "$PREFIX/share/opm/"
```

## Linux

Install Git, a C compiler and Rust (with `rustup` if your distribution’s Rust is older than 1.85). Then:

```sh
git clone https://github.com/Reingl/OPM.git
cd OPM
cargo build --release -p opm
mkdir -p "$HOME/.local/bin" "$HOME/.local/share/opm"
install -m 755 target/release/opm "$HOME/.local/bin/opm"
cp -r assets/audio "$HOME/.local/share/opm/"
```

Make sure `$HOME/.local/bin` is on your `PATH`.

## Prebuilt releases

Check the assets on the [releases page](https://github.com/Reingl/OPM/releases). Releases built by `opm release` are named `opm-VERSION-OS-ARCH.tar.gz` with a `.sha256` file, where `OS` is `android` or `linux`. Use one only if it lists your platform.

With both files downloaded into one folder (replace the capitals):

```sh
sha256sum -c opm-VERSION-OS-ARCH.tar.gz.sha256
mkdir opm-unpacked
tar -xzf opm-VERSION-OS-ARCH.tar.gz -C opm-unpacked
ls -R opm-unpacked
```

Copy `bin/opm` into a directory on your `PATH`, and `share/opm` next to it (`$PREFIX/share/opm` on Termux). Older releases may have a different layout, so check the `ls` output.

## Audio player

OPM plays sound through `mpv`, so copying the audio files is not enough on its own. Install it with `pkg install mpv` on Termux or your distribution’s package manager. Some sounds can fall back to `termux-media-player`. Without a player, commands still work, but expect silence.

## PATH for installed packages

OPM installs packages into its own root, `~/.local/share/opm/root`, and does not edit your shell configuration. To run commands from packages that ship a `bin/` folder, add this to your shell profile:

```sh
export PATH="$PATH:$HOME/.local/share/opm/root/bin"
```

## Verify

```sh
opm --version
opm target
opm doctor
```

A configuration file is optional. See [Configuration](CONFIGURATION.md). Next: [Quick start](QUICKSTART.md).
