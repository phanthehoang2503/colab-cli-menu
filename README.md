# colab-menu

> An interactive Rust TUI wrapper for Google Colab CLI — manage sessions, SSH, rsync, and remote files without memorizing a single flag.

## Features

- **Interactive Arrow-Key Menus**: Full-screen redraws (`Clear` + `Purge`), `↑/↓` (`j/k`) navigation, `←/→` 2-column workspace grid, single-key shortcuts, and `[y/N]` confirmations.
- **Session Lifecycle**: List active runtimes, inspect hardware/compute units, spin up new GPU/TPU/CPU sessions (with High-RAM toggle), restart kernels, or stop sessions.
- **Workspace & File Transfer**:
  - **Rsync** & **Auto-Sync** watcher for local project folders.
  - **Zip Pack & Upload** (automatically skips `.git`, `node_modules`, `target`, `__pycache__`, etc.).
  - **Smart Chunked Upload** for large files.
  - **Google Drive Mount** helper.
- **Remote File Browser**: Browse `/content` (or any path), preview files, download, upload, and delete with confirmation.
- **Live Log Streaming**: Auto-detect remote logs and tail them live (with optional local save).
- **WSL / Windows Friendly**: Automatic Windows/UNC → WSL path normalization (`wslpath`) and SSH `ControlMaster` cleanup to prevent `HTTP 429: Already-active SSH session` errors.

## Prerequisites

- [Google Colab CLI](https://github.com/googlecolab/colab-cli) (`colab`) installed and available in `PATH` (or `~/.local/bin/colab`)
- OpenSSH (`ssh`) for remote file browsing, log streaming, and interactive SSH
- `rsync` (optional, for fast folder sync)

## Installation

### From source

```bash
git clone https://github.com/phanthehoang2503/colab-cli-menu.git
cd colab-cli-menu
cargo install --path .
```

Or build the release binary directly:

```bash
cargo build --release
cp target/release/colab-menu ~/.local/bin/colab-menu
```

## Usage

```bash
colab-menu
```

### Controls

| Key | Action |
|---|---|
| `↑` / `↓` or `j` / `k` | Move selection |
| `←` / `→` or `h` / `l` | Switch column (2-column menus) |
| `Enter` | Select / open item |
| `Esc` / `q` | Back / quit |
| `1`–`9`, `r`, `n`, `m`, ... | Direct shortcut keys shown in `[ ]` |

## License

[MIT](LICENSE)
