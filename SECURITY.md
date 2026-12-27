# Security Policy

## Supported Versions

| Version | Supported |
| ------- | --------- |
| `0.3.x` | Yes |
| `< 0.3.0` | No |

Please upgrade to the latest `0.3.x` release before reporting an issue.

## Reporting a Vulnerability

Please **do not** report security vulnerabilities through public GitHub issues.

Instead, open a private report via GitHub Security Advisories:

- https://github.com/phaze7r/copyzer/security/advisories/new

Include as much of the following as you can:

- Copyzer version (`copyzer --version`) and OS / distro
- Steps to reproduce or a minimal proof of concept
- Impact assessment (e.g., data loss, path traversal, unintended device writes)

## Security & Privacy Model

- **Read-only extraction:** Pulling media from an iPhone only reads `DCIM/` and stages a local read-only/immutable copy of `PhotoData/Photos.sqlite` to query user-created albums. Originals on the device are never modified or deleted.
- **Sandboxed Send to iPhone:** Sending files back to an iPhone writes strictly inside the selected Files-visible app's `Documents/<folder>/` sandbox (default `Copyzer`), using atomic `<name>.copyzer.part` writes verified against the exact source byte size before rename. Colliding files with different sizes are disambiguated rather than overwritten.
- **Local isolation & path safety:** Temporary mount points (`ifuse` / `afcclient` staging) and the cache directory (`~/.cache/copyzer/`) are created with `0700` permissions. Destination folder and file names are sanitized to prevent path traversal, and home directory paths are shortened to `~/` in the TUI.
- **Transfer log:** Every copy and send is recorded locally in `~/.local/state/copyzer/transfers.log` (`%LOCALAPPDATA%\copyzer\` on Windows): file names that failed, destination path and error text. It is never sent anywhere, is created `0600` on Unix, and is trimmed past 1 MiB. Delete it at any time.
- **Network behavior:** Copyzer has zero telemetry and only makes a single HEAD request to `https://github.com/phaze7r/copyzer/releases/latest` at most once every 24 hours (cached in `~/.cache/copyzer/update-check.json`) to check for newer releases. Disable it with `COPYZER_NO_UPDATE_CHECK=1`.
- **Release verification:** `install.sh` verifies downloaded release archives against their published `.sha256` checksums before installation.
