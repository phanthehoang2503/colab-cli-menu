# colab-menu

> An interactive Rust TUI wrapper for Google Colab CLI — manage sessions, SSH, rsync, and remote files without memorizing a single flag.

## Features

- **Interactive Arrow-Key Menus**: Full-screen redraws (`Clear` + `Purge`), `↑/↓` (`j/k`) navigation, `←/→` 2-column workspace grid, single-key shortcuts, and `[y/N]` confirmations.
- **Environment Diagnostics (`colab-menu doctor`)**: Preflight check for OS/WSL environment, `colab` binary, Python + `colab_cli` importability, OAuth token status/expiry, OpenSSH `ControlMaster` capability, and `rsync`.
- **Session Lifecycle**: List active runtimes, inspect hardware/compute units, spin up new GPU/TPU/CPU sessions (with High-RAM toggle and **Quick Launch** preset reuse), restart kernels, or stop sessions.
- **Persistent Workspace Memory (`state.json`)**: Automatically remembers sync paths, log paths, File Manager `cwd`, last hardware preset, and saved command snippets across restarts (`~/.config/colab-menu/state.json` on Linux/WSL, `%APPDATA%\colab-menu\state.json` on Windows, or `COLAB_MENU_STATE_PATH`).
- **1-Key GPU / RAM / Disk Snapshot (`g`)**: View live `nvidia-smi` GPU utilization/VRAM, host RAM, `/content` disk usage, and top Python processes in one keystroke.
- **Workspace & File Transfer**:
  - **Rsync** & **Auto-Sync** watcher for local project folders.
  - **Zip Pack & Upload** (automatically skips `.git`, `node_modules`, `target`, `__pycache__`, etc., with Zip Slip protection and remote free disk space preflight checks).
  - **Smart Chunked Upload** for large files (explicit part manifest, remote disk preflight check, and automatic cleanup on partial failure).
  - **Google Drive Mount** helper.
- **Remote File Browser**: Browse `/content` (or any path), filter entries live (`/`), inspect up to 500 lines in a scrollable pager, download files or archive-and-download folders (`.zip` via `z`), upload, and delete with confirmation.
- **Quick Command Snippets (`9`)**: Run built-in ML/system snippets (`nvidia-smi`, `df`, `ps`, PyTorch CUDA check, ML packages) or save/reuse your own custom commands.
- **Live Log Streaming**: Auto-detect remote logs and tail them live (with optional local save).
- **1-Click IDE Remote-SSH (`v`)**: Automatically write/update managed `~/.ssh/config` host blocks for **VS Code**, **Cursor**, or **Windsurf** (including Windows-host SSH config sync when running inside WSL), clear `429` locks, and attach straight to `/content/...`.
- **Web UI Tunnel Manager (`p`)**: Toggle local `ssh -L` port forwards for **TensorBoard (`6006`)**, **JupyterLab (`8888`)**, **Gradio (`7860`)**, **ComfyUI (`8188`)**, **MLflow (`5000`)**, or custom ports over a single `ssh -N` session.
- **Direct Browser Open & Clipboard (`8`)**: Automatically open session URLs in your default browser and copy them to clipboard.
- **Cross-Platform Support**: Runs natively on **Linux**, **Windows**, and **WSL** with platform-appropriate path handling, OpenSSH settings, and `ControlMaster` behavior.

## Cross-Platform & SSH Behavior

- **Linux / WSL**:
  - Uses OpenSSH `ControlMaster=auto` (`ControlPersist=60s`) with a per-session control socket in the temp directory to reuse tunnels and reduce `HTTP 429: Already-active SSH session` errors.
  - On WSL, Windows and UNC paths (e.g. `D:\project` or `\\server\share`) are automatically converted via `wslpath`.
- **Native Windows (Win32-OpenSSH)**:
  - Win32-OpenSSH does not support Unix domain socket `ControlMaster` multiplexing, so `colab-menu` automatically sets `ControlMaster=no` and `UserKnownHostsFile=nul`.
  - Runs `colab.exe` / `python` via `PATH` (`PATHEXT` aware) without invoking `wslpath`.

## Prerequisites

- [Google Colab CLI](https://github.com/googlecolab/colab-cli) (`colab`) installed and available in `PATH` (or `~/.local/bin/colab`)
- Python environment with `colab_cli` importable
- OpenSSH (`ssh`) for remote file browsing, log streaming, and interactive SSH
- `rsync` (optional, for fast incremental folder sync; Zip pack & upload works without `rsync`)

### Environment Variable Overrides

| Variable | Purpose |
|---|---|
| `COLAB_MENU_COLAB_BIN` | Override the path/command used for the `colab` binary |
| `COLAB_MENU_PYTHON_BIN` | Override the Python interpreter used for `colab_cli` / token checks |

## Installation

### Prebuilt Binaries (GitHub Releases)

Download the archive for your platform from [GitHub Releases](https://github.com/phanthehoang2503/colab-cli-menu/releases):

- **Linux (x86_64)**: `colab-menu-x86_64-unknown-linux-gnu.tar.gz`
- **Windows (x86_64)**: `colab-menu-x86_64-pc-windows-msvc.zip`

Verify your download against `SHA256SUMS.txt` (e.g. `sha256sum -c SHA256SUMS.txt --ignore-missing`), extract the archive, and place `colab-menu` (or `colab-menu.exe`) on your `PATH`.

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

Launch the interactive TUI:

```bash
colab-menu
```

Run environment diagnostics before troubleshooting connection or dependency issues:

```bash
colab-menu doctor
```

(`colab-menu doctor` exits `0` when all required checks pass—even with optional warnings—and `1` if any required check fails.)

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
