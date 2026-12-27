# Epoch (`epoch`)

> Command-scoped workspace time-travel, instant undo, and ephemeral branching.

[![CI](https://github.com/nur-srijan/epoch-cli/actions/workflows/ci.yml/badge.svg)](https://github.com/nur-srijan/epoch-cli/actions/workflows/ci.yml)
[![Rust-Clippy](https://github.com/nur-srijan/epoch-cli/actions/workflows/rust-clippy.yml/badge.svg)](https://github.com/nur-srijan/epoch-cli/actions/workflows/rust-clippy.yml)
[![Release](https://github.com/nur-srijan/epoch-cli/actions/workflows/release.yml/badge.svg)](https://github.com/nur-srijan/epoch-cli/actions/workflows/release.yml)

`epoch` wraps command execution in content-addressed workspace snapshots stored under `.epoch/`. Every run captures pre/post file state, stdout/stderr (with secret redaction), exit code, and timing so you can inspect diffs, undo steps, rewind to any point, branch timelines, and export runbooks.

## Install

### Shell (macOS / Linux)

```sh
curl -fsSL https://github.com/nur-srijan/epoch-cli/releases/latest/download/install.sh | sh
```

Optional overrides:

```sh
EPOCH_VERSION=v0.3.0 EPOCH_INSTALL_DIR=/usr/local/bin \
  curl -fsSL https://github.com/nur-srijan/epoch-cli/releases/latest/download/install.sh | sh
```

### PowerShell (Windows)

```powershell
irm https://github.com/nur-srijan/epoch-cli/releases/latest/download/install.ps1 | iex
```

Optional overrides: `$env:EPOCH_VERSION = "v0.3.0"`, `$env:EPOCH_INSTALL_DIR = "C:\path\to\bin"`.

### Manual Download (GitHub Releases)

Download the archive for your platform (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `aarch64-apple-darwin`, `x86_64-apple-darwin`, or `x86_64-pc-windows-msvc`) and `SHA256SUMS` from [GitHub Releases](https://github.com/nur-srijan/epoch-cli/releases), verify the checksum, and extract `epoch` onto your `PATH`:

```sh
sha256sum -c --ignore-missing SHA256SUMS   # macOS: shasum -a 256 -c --ignore-missing SHA256SUMS
tar -xzf epoch-*.tar.gz
```

### From Source

```bash
cargo install --path .
```

## Quick Start

```bash
# Start an interactive Epoch-tracked shell session (auto-initializes .epoch/)
epoch
epoch shell --prompt

# Or initialize .epoch/ explicitly and wrap individual commands
epoch init
epoch run --tag baseline -- cargo test
epoch r --shell "echo 'v2' > config.txt && make build"

# Inspect status, history, step output, and diffs
epoch status
epoch log --changes --limit 10
epoch show HEAD
epoch diff HEAD~1 HEAD

# Smart undo skips read-only steps (use --step to undo strictly one step)
epoch undo
epoch undo --step
epoch rewind #2 --before --dry-run
epoch rewind baseline

# Branch & switch timelines
epoch branch experiment --switch
epoch co main

# Launch interactive TUI
epoch ui
```

## Commands

| Command | Aliases | Description |
| --- | --- | --- |
| `epoch` / `epoch shell [--prompt] [--shell <s>] [--no-redact]` | | Start an interactive PTY shell session (zsh, bash, fish) that records every command automatically |
| `epoch init` | | Initialize `.epoch/` and record baseline step `#0` |
| `epoch run [--tag <t>] [--shell] [--no-redact] [--] <cmd...>` | `r` | Execute a command, capture snapshots/output, and propagate its exit code |
| `epoch checkpoint [-m <msg>] [--tag <t>]` | `chk` | Record a manual workspace snapshot |
| `epoch status` | `s` | Show active branch, `HEAD`, blob stats, and unrecorded workspace changes |
| `epoch log [--branch <b>] [--all] [-n <limit>] [--grep <q>] [-c\|--changes]` | `l` | List step history with exit badges, durations, tags, `[TUI]` badges, and diff counts |
| `epoch show <ref> [--output] [--diff]` | | Show step metadata, stdout/stderr, and colorized unified diff |
| `epoch diff [from] [to]` | `d` | Show unified diff (`HEAD` vs live, `<from>` vs live, or `<from>` vs `<to>`) |
| `epoch undo [--step] [--dry-run] [--force]` | `u` | Smart-undo last file-changing step (or strictly one step with `--step`) |
| `epoch rewind <ref> [--before] [--dry-run] [--force]` | | Restore workspace to `<ref>` (or its pre-execution snapshot with `--before`) |
| `epoch branch [name] [--at <ref>] [-s\|--switch] [-d\|--delete <name>]` | | List, create, or delete timeline branches |
| `epoch checkout <branch> [--dry-run] [--force]` | `co` | Switch active branch and restore its workspace files |
| `epoch export [-f md\|sh\|json] [-b <branch>] [--only-ok] [-o <file>]` | | Export branch history as Markdown, Bash runbook, or JSON |
| `epoch ui` | | Open the interactive terminal UI (`c` toggles `--changes`, auto-refreshes live) |
| `epoch gc` | | Prune unreferenced object blobs from `.epoch/objects` |

## References & Safety

- **Step references:** `HEAD`, `HEAD^`, `HEAD~N`, `#N`, `N`, `<branch>`, or `<tag>` (resolves to the latest step with that tag).
- **Safety checkpoints:** `undo`, `rewind`, and `checkout` automatically save unrecorded workspace edits as a `SafetyCheckpoint` step before modifying files (unless `--force` or `--dry-run` is passed).
- **Ignores & Redaction:** Respects `.gitignore`, `.git/info/exclude`, `.epochignore`, and built-in excludes (`.epoch`, `.git`, `target`, `node_modules`, `.venv`, `__pycache__`, `.DS_Store`). Secret patterns and sensitive env values are redacted from captured output by default (`--no-redact` disables).
- **Colors:** ANSI colors are enabled when stdout/stderr is a TTY and `NO_COLOR` is unset.

## Releasing

Tag a release matching `Cargo.toml`'s version and push the tag; `.github/workflows/release.yml` builds prebuilt archives for Linux (`x86_64` & `aarch64`), macOS (`aarch64` & `x86_64`), and Windows, attaches `install.sh`, `install.ps1`, and `SHA256SUMS`, and creates a GitHub Release:

```bash
git tag v0.3.0
git push origin v0.3.0
```

## License

MIT — see [LICENSE](LICENSE).
