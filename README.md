<div align="center">
  <img src="pkgbuild/copyzer.svg" alt="Copyzer logo" width="96" height="96" />
  <h1>Copyzer</h1>
  <p><strong>Copy photos and videos off your iPhone, fast, from the terminal.</strong><br />
  Linux, macOS and Windows.</p>
  <p>
    <a href="https://github.com/phaze7r/copyzer/releases/latest">Latest release</a> &bull;
    <a href="https://phaze7r.github.io/copyzer/">Website</a> &bull;
    <a href="LICENSE">MIT license</a> &bull;
    Built by <a href="https://texodus.tech">Texodus</a>
  </p>
</div>

![Copyzer showing photos grouped by year and month](docs/assets/tui-main.png)

## What it does

- Browse your iPhone by **year and month**, **albums**, or **DCIM folders**, and copy what you select.
- **Send** files from your computer back to the iPhone.
- Shows **time left**, and keeps a **log** of every transfer.
- **Safe:** never changes or deletes originals, never overwrites your files, and skips ones you already have.

## Install

**Arch / Omarchy, Linux, macOS**

```bash
curl -fsSL https://raw.githubusercontent.com/phaze7r/copyzer/main/install.sh | bash
```

On Arch this adds the `[copyzer]` pacman repo, so normal system updates keep it current. On other systems, add `-s -- --user` after `bash` to install into `~/.local/bin`.

**Windows:** download the ZIP from the [latest release](https://github.com/phaze7r/copyzer/releases/latest).

**Cargo:** `cargo install --git https://github.com/phaze7r/copyzer`

### You also need

| System | Command |
| --- | --- |
| Arch | `sudo pacman -S ifuse libimobiledevice usbmuxd` |
| Debian / Ubuntu | `sudo apt install ifuse libimobiledevice6 libimobiledevice-utils usbmuxd` |
| Fedora | `sudo dnf install ifuse libimobiledevice libimobiledevice-utils usbmuxd` |
| macOS | `brew install libimobiledevice` |
| Windows | Install `libimobiledevice` and add it to your `PATH` |

## Use

1. Plug in your iPhone and unlock it.
2. Tap **Allow** and **Trust** if asked.
3. Run `copyzer`.

| Key | Action |
| --- | --- |
| `1`–`4` or `Tab` | Switch view |
| `↑` `↓` or `j` `k` | Move |
| `Space` / `a` | Select one / all |
| `Enter` | Copy or send |
| `d` | Change folder |
| `r` | Rescan |
| `?` | All shortcuts |
| `q` | Cancel or quit |

Without the interface:

```bash
copyzer doctor                          # check the setup
copyzer copy --year 2026 --month 11     # copy one month
copyzer send --list-apps                # apps that can receive files
copyzer send --app org.videolan.vlc-ios ~/Pictures/Trip/
```

**Copy didn't finish?** Check `~/.local/state/copyzer/transfers.log`. `START` with no `END` means it was interrupted.

## Coming next

Planned, not built yet:

- **Copy since last backup:** one key to grab only what's new.
- **Format conversion:** optional HEIC → JPEG and MOV → MP4.
- **Previews:** thumbnails in the terminal.
- **Older iPhones:** better Lightning and iOS 12–15 support.

## Contributing

Found a bug? [Open an issue](https://github.com/phaze7r/copyzer/issues) with the output of `copyzer doctor`, your iPhone model, iOS version and system.

Sending a fix? Run these first, then open a pull request:

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Security reports and privacy details: [SECURITY.md](SECURITY.md).
