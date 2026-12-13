use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::EpochError;
use crate::pty::{PtyRunConfig, PtyTranscript};
use crate::store::EpochStore;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    Zsh,
    Bash,
    Fish,
}

impl ShellKind {
    pub fn default_program(self) -> &'static str {
        match self {
            ShellKind::Zsh => "zsh",
            ShellKind::Bash => "bash",
            ShellKind::Fish => "fish",
        }
    }
}

fn shell_kind_from_path(raw: &str) -> Option<ShellKind> {
    let base = raw
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let stem = base.strip_suffix(".exe").unwrap_or(&base);
    match stem {
        "zsh" => Some(ShellKind::Zsh),
        "bash" => Some(ShellKind::Bash),
        "fish" => Some(ShellKind::Fish),
        _ => None,
    }
}

fn detect_shell_with_env(override_shell: Option<&str>, env_shell: Option<&str>) -> ShellKind {
    if let Some(ov) = override_shell.map(str::trim).filter(|s| !s.is_empty()) {
        return shell_kind_from_path(ov).unwrap_or(ShellKind::Bash);
    }
    if let Some(env_val) = env_shell.map(str::trim).filter(|s| !s.is_empty()) {
        return shell_kind_from_path(env_val).unwrap_or(ShellKind::Bash);
    }
    ShellKind::Bash
}

pub fn detect_shell(override_shell: Option<&str>) -> ShellKind {
    let env_shell = std::env::var("SHELL").ok();
    detect_shell_with_env(override_shell, env_shell.as_deref())
}

fn resolve_shell_program(override_shell: Option<&str>, kind: ShellKind) -> String {
    if let Some(ov) = override_shell.map(str::trim).filter(|s| !s.is_empty()) {
        if shell_kind_from_path(ov) == Some(kind) {
            return ov.to_string();
        }
        return kind.default_program().to_string();
    }
    if let Ok(env_shell) = std::env::var("SHELL") {
        let trimmed = env_shell.trim();
        if !trimmed.is_empty() && shell_kind_from_path(trimmed) == Some(kind) {
            return trimmed.to_string();
        }
    }
    kind.default_program().to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShellSessionOptions {
    pub prompt: bool,
    pub shell: Option<String>,
    pub no_redact: bool,
}

pub fn should_skip_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return true;
    }

    let first = trimmed.split_whitespace().next().unwrap_or("");
    if first == "epoch" {
        return true;
    }

    let is_compound = trimmed.contains("&&")
        || trimmed.contains("||")
        || trimmed.contains(';')
        || trimmed.contains('|')
        || trimmed.contains('\n');
    !is_compound
        && matches!(
            first,
            "cd" | "pushd" | "popd" | "clear" | "reset" | "exit" | "logout"
        )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZshHookFiles {
    pub zshenv: String,
    pub zprofile: String,
    pub zshrc: String,
    pub zlogin: String,
}

pub fn generate_zsh_hook_files() -> ZshHookFiles {
    let zshenv = r#"_epoch_orig="${EPOCH_ORIG_ZDOTDIR:-$HOME}"
[[ -f "$_epoch_orig/.zshenv" ]] && source "$_epoch_orig/.zshenv"
unset _epoch_orig
if [[ -n "${EPOCH_ZDOTDIR:-}" ]]; then
  export ZDOTDIR="$EPOCH_ZDOTDIR"
fi
"#
    .to_string();

    let zprofile = r#"_epoch_orig="${EPOCH_ORIG_ZDOTDIR:-$HOME}"
[[ -f "$_epoch_orig/.zprofile" ]] && source "$_epoch_orig/.zprofile"
unset _epoch_orig
"#
    .to_string();

    let zlogin = r#"_epoch_orig="${EPOCH_ORIG_ZDOTDIR:-$HOME}"
[[ -f "$_epoch_orig/.zlogin" ]] && source "$_epoch_orig/.zlogin"
unset _epoch_orig
"#
    .to_string();

    let zshrc = r#"_epoch_orig="${EPOCH_ORIG_ZDOTDIR:-$HOME}"
if [[ -n "${EPOCH_ORIG_ZDOTDIR:-}" ]]; then
  export ZDOTDIR="$EPOCH_ORIG_ZDOTDIR"
else
  unset ZDOTDIR
fi
[[ -f "$_epoch_orig/.zshrc" ]] && source "$_epoch_orig/.zshrc"
unset _epoch_orig

autoload -Uz add-zsh-hook

_epoch_skip_cmd() {
  local cmd="$1"
  cmd="${cmd#"${cmd%%[![:space:]]*}"}"
  [[ -z "$cmd" ]] && return 0
  local first="${cmd%%[[:space:]]*}"
  [[ "$first" == "epoch" ]] && return 0
  if [[ "$cmd" != *"&&"* && "$cmd" != *"||"* && "$cmd" != *";"* && "$cmd" != *"|"* && "$cmd" != *$'\n'* ]]; then
    case "$first" in
      cd|pushd|popd|clear|reset|exit|logout) return 0 ;;
    esac
  fi
  return 1
}

typeset -g _epoch_in_cmd=0

_epoch_preexec() {
  local cmd="$1"
  if _epoch_skip_cmd "$cmd"; then
    _epoch_in_cmd=0
    return
  fi
  _epoch_in_cmd=1
  "$EPOCH_BIN" __hook pre --cmd="$cmd" --cwd="$PWD" >/dev/null 2>&1 || true
}

_epoch_precmd() {
  local ec=$?
  if (( _epoch_in_cmd )); then
    _epoch_in_cmd=0
    local branch
    branch="$("$EPOCH_BIN" __hook post --exit-code="$ec" --cwd="$PWD" 2>/dev/null)" && [[ -n "$branch" ]] && export EPOCH_BRANCH="$branch"
  else
    local branch
    branch="$("$EPOCH_BIN" __hook sync 2>/dev/null)" && [[ -n "$branch" ]] && export EPOCH_BRANCH="$branch"
  fi
  if [[ "${EPOCH_PROMPT:-0}" == "1" && "${PROMPT:-}" != *'[epoch:'* ]]; then
    setopt PROMPT_SUBST
    PROMPT='[epoch:$EPOCH_BRANCH] '"${PROMPT:-%m%# }"
  fi
}

add-zsh-hook preexec _epoch_preexec
add-zsh-hook precmd _epoch_precmd

if [[ "${EPOCH_PROMPT:-0}" == "1" ]]; then
  setopt PROMPT_SUBST
  PROMPT='[epoch:$EPOCH_BRANCH] '"${PROMPT:-%m%# }"
fi
"#
    .to_string();

    ZshHookFiles {
        zshenv,
        zprofile,
        zshrc,
        zlogin,
    }
}

pub fn generate_bash_rcfile() -> String {
    r#"[[ -f "$HOME/.bashrc" ]] && source "$HOME/.bashrc"

_epoch_skip_cmd() {
  local cmd="$1"
  cmd="${cmd#"${cmd%%[![:space:]]*}"}"
  [[ -z "$cmd" ]] && return 0
  local first="${cmd%%[[:space:]]*}"
  [[ "$first" == "epoch" ]] && return 0
  if [[ "$cmd" != *"&&"* && "$cmd" != *"||"* && "$cmd" != *";"* && "$cmd" != *"|"* && "$cmd" != *$'\n'* ]]; then
    case "$first" in
      cd|pushd|popd|clear|reset|exit|logout) return 0 ;;
    esac
  fi
  return 1
}

_epoch_in_cmd=0
_epoch_at_prompt=0
_epoch_last_histnum=""
_epoch_orig_prompt_command="${PROMPT_COMMAND:-}"

_epoch_precmd() {
  local ec=$?
  _epoch_at_prompt=0
  if [[ "${_epoch_in_cmd:-0}" == "1" ]]; then
    _epoch_in_cmd=0
    local branch
    branch="$("$EPOCH_BIN" __hook post --exit-code="$ec" --cwd="$PWD" 2>/dev/null)" && [[ -n "$branch" ]] && export EPOCH_BRANCH="$branch"
  else
    local branch
    branch="$("$EPOCH_BIN" __hook sync 2>/dev/null)" && [[ -n "$branch" ]] && export EPOCH_BRANCH="$branch"
  fi
  if [[ -n "${_epoch_orig_prompt_command:-}" ]]; then
    eval "$_epoch_orig_prompt_command"
  fi
  if [[ "${EPOCH_PROMPT:-0}" == "1" && "${PS1:-}" != *"[epoch:"* ]]; then
    PS1='[epoch:$EPOCH_BRANCH] '"${PS1:-\\u@\\h:\\w\\$ }"
  fi
  local hline
  hline="$(HISTTIMEFORMAT= builtin history 1 2>/dev/null)"
  hline="${hline#"${hline%%[![:space:]]*}"}"
  _epoch_last_histnum="${hline%%[!0-9]*}"
  _epoch_at_prompt=1
}

_epoch_debug_trap() {
  [[ -n "${COMP_LINE:-}" ]] && return
  [[ "${_epoch_at_prompt:-0}" != "1" ]] && return
  [[ "$BASH_COMMAND" == "_epoch_precmd" ]] && return
  _epoch_at_prompt=0
  local cmd="$BASH_COMMAND"
  local hline
  hline="$(HISTTIMEFORMAT= builtin history 1 2>/dev/null)"
  hline="${hline#"${hline%%[![:space:]]*}"}"
  local hnum="${hline%%[!0-9]*}"
  if [[ -n "$hnum" && "$hnum" != "${_epoch_last_histnum:-}" ]]; then
    local hcmd="${hline#"$hnum"}"
    [[ "$hcmd" == "* "* ]] && hcmd="${hcmd#\*}"
    hcmd="${hcmd#"${hcmd%%[![:space:]]*}"}"
    [[ -n "$hcmd" ]] && cmd="$hcmd"
  fi
  if _epoch_skip_cmd "$cmd"; then
    _epoch_in_cmd=0
    return
  fi
  _epoch_in_cmd=1
  "$EPOCH_BIN" __hook pre --cmd="$cmd" --cwd="$PWD" >/dev/null 2>&1 || true
}

PROMPT_COMMAND="_epoch_precmd"
trap '_epoch_debug_trap' DEBUG

if [[ "${EPOCH_PROMPT:-0}" == "1" && "${PS1:-}" != *"[epoch:"* ]]; then
  PS1='[epoch:$EPOCH_BRANCH] '"${PS1:-\\u@\\h:\\w\\$ }"
fi
"#
    .to_string()
}

pub fn generate_fish_script() -> String {
    r#"function _epoch_skip_cmd --argument-names cmd
  set -l trimmed (string trim -- "$cmd")
  if test -z "$trimmed"
    return 0
  end
  set -l parts (string split -m 1 ' ' -- (string replace -ra '[[:space:]]+' ' ' -- "$trimmed"))
  set -l first "$parts[1]"
  if test "$first" = "epoch"
    return 0
  end
  if not string match -rq '(&&|\|\||;|\|)' -- "$trimmed"
    switch "$first"
      case cd pushd popd clear reset exit logout
        return 0
    end
  end
  return 1
end

function _epoch_restore_status --argument-names ec
  return $ec
end

set -g _epoch_in_cmd 0

function _epoch_preexec --on-event fish_preexec
  set -l cmd "$argv[1]"
  if _epoch_skip_cmd "$cmd"
    set -g _epoch_in_cmd 0
    return
  end
  set -g _epoch_in_cmd 1
  "$EPOCH_BIN" __hook pre --cmd="$cmd" --cwd="$PWD" >/dev/null 2>&1; or true
end

if functions -q fish_prompt
  functions -c fish_prompt _epoch_orig_fish_prompt
else
  function _epoch_orig_fish_prompt
    printf '%s> ' (prompt_pwd)
  end
end

function fish_prompt
  set -l ec $status
  if test "$_epoch_in_cmd" = "1"
    set -g _epoch_in_cmd 0
    set -l branch ("$EPOCH_BIN" __hook post --exit-code="$ec" --cwd="$PWD" 2>/dev/null)
    if test $status -eq 0 -a -n "$branch"
      set -gx EPOCH_BRANCH "$branch"
    end
  else
    set -l branch ("$EPOCH_BIN" __hook sync 2>/dev/null)
    if test $status -eq 0 -a -n "$branch"
      set -gx EPOCH_BRANCH "$branch"
    end
  end
  if test "$EPOCH_PROMPT" = "1"
    echo -n "[epoch:$EPOCH_BRANCH] "
  end
  _epoch_restore_status $ec
  _epoch_orig_fish_prompt
end
"#
    .to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookCliAction {
    Pre { cmd: String, cwd: PathBuf },
    Post { exit_code: i32, cwd: PathBuf },
    Sync,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
enum HookRequest {
    Pre { cmd: String, cwd: PathBuf },
    Post { exit_code: i32, cwd: PathBuf },
    Sync,
}

impl From<HookCliAction> for HookRequest {
    fn from(action: HookCliAction) -> Self {
        match action {
            HookCliAction::Pre { cmd, cwd } => HookRequest::Pre { cmd, cwd },
            HookCliAction::Post { exit_code, cwd } => HookRequest::Post { exit_code, cwd },
            HookCliAction::Sync => HookRequest::Sync,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct HookResponse {
    ok: bool,
    branch: Option<String>,
    error: Option<String>,
}

#[cfg(unix)]
fn wait_for_transcript_quiet(transcript: &Arc<Mutex<PtyTranscript>>) {
    let deadline = Instant::now() + Duration::from_millis(45);
    loop {
        let elapsed = transcript.lock().unwrap().last_activity().elapsed();
        if elapsed >= Duration::from_millis(8) || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[cfg(unix)]
struct PendingCommand {
    cmd: String,
    pre_snapshot: String,
    started_at: Instant,
}

#[cfg(unix)]
struct HookServer {
    sock_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

#[cfg(unix)]
impl HookServer {
    fn start(
        sock_path: PathBuf,
        mut store: EpochStore,
        transcript: Arc<Mutex<PtyTranscript>>,
    ) -> crate::Result<Self> {
        use std::os::unix::net::UnixListener;

        if sock_path.exists() {
            let _ = std::fs::remove_file(&sock_path);
        }

        let listener = UnixListener::bind(&sock_path)?;
        listener.set_nonblocking(true)?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_flag = Arc::clone(&shutdown);

        let thread = std::thread::spawn(move || {
            let mut pending: Option<PendingCommand> = None;

            while !shutdown_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

                        let mut line = String::new();
                        let read_res = {
                            let mut reader = BufReader::new(&stream);
                            reader.read_line(&mut line)
                        };

                        let resp = match read_res {
                            Ok(0) => continue,
                            Ok(_) => match serde_json::from_str::<HookRequest>(line.trim()) {
                                Ok(req) => {
                                    handle_hook_request(req, &mut store, &transcript, &mut pending)
                                }
                                Err(err) => HookResponse {
                                    ok: false,
                                    branch: None,
                                    error: Some(format!("invalid hook request: {err}")),
                                },
                            },
                            Err(err) => HookResponse {
                                ok: false,
                                branch: None,
                                error: Some(format!("failed reading hook request: {err}")),
                            },
                        };

                        if let Ok(payload) = serde_json::to_string(&resp) {
                            let _ = stream.write_all(payload.as_bytes());
                            let _ = stream.write_all(b"\n");
                            let _ = stream.flush();
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            sock_path,
            shutdown,
            thread: Some(thread),
        })
    }

    fn stop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        if self.sock_path.exists() {
            let _ = std::fs::remove_file(&self.sock_path);
        }
    }
}

#[cfg(unix)]
impl Drop for HookServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(unix)]
fn handle_hook_request(
    req: HookRequest,
    store: &mut EpochStore,
    transcript: &Arc<Mutex<PtyTranscript>>,
    pending: &mut Option<PendingCommand>,
) -> HookResponse {
    match req {
        HookRequest::Pre { cmd, cwd: _ } => {
            let _ = transcript.lock().unwrap().drain_segment();
            match store.begin_hook_step() {
                Ok(pre_snapshot) => {
                    *pending = Some(PendingCommand {
                        cmd,
                        pre_snapshot,
                        started_at: Instant::now(),
                    });
                    HookResponse {
                        ok: true,
                        branch: None,
                        error: None,
                    }
                }
                Err(err) => HookResponse {
                    ok: false,
                    branch: None,
                    error: Some(err.to_string()),
                },
            }
        }
        HookRequest::Post { exit_code, cwd } => {
            wait_for_transcript_quiet(transcript);
            let snap = transcript.lock().unwrap().drain_segment();
            if let Some(pending_cmd) = pending.take() {
                let duration_ms = pending_cmd.started_at.elapsed().as_millis() as u64;
                if let Err(err) = store.finish_hook_step(
                    pending_cmd.cmd,
                    cwd,
                    pending_cmd.pre_snapshot,
                    exit_code,
                    duration_ms,
                    snap.output,
                    snap.truncated,
                    snap.interactive_tui,
                ) {
                    return HookResponse {
                        ok: false,
                        branch: None,
                        error: Some(err.to_string()),
                    };
                }
            }
            match store.state() {
                Ok(state) => HookResponse {
                    ok: true,
                    branch: Some(state.active_branch),
                    error: None,
                },
                Err(err) => HookResponse {
                    ok: false,
                    branch: None,
                    error: Some(err.to_string()),
                },
            }
        }
        HookRequest::Sync => match store.state() {
            Ok(state) => HookResponse {
                ok: true,
                branch: Some(state.active_branch),
                error: None,
            },
            Err(err) => HookResponse {
                ok: false,
                branch: None,
                error: Some(err.to_string()),
            },
        },
    }
}

#[cfg(unix)]
fn send_hook_request_to_socket(
    sock_path: &Path,
    action: HookCliAction,
) -> crate::Result<HookResponse> {
    use std::os::unix::net::UnixStream;

    let mut stream = UnixStream::connect(sock_path).map_err(|e| {
        EpochError::Other(format!(
            "Failed to connect to Epoch shell socket {}: {e}",
            sock_path.display()
        ))
    })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let req = HookRequest::from(action);
    let payload = serde_json::to_string(&req)?;
    stream.write_all(payload.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;

    let mut reader = BufReader::new(&stream);
    let mut resp_line = String::new();
    let n = reader.read_line(&mut resp_line)?;
    if n == 0 {
        return Err(EpochError::Other(
            "Epoch shell socket closed without a response".to_string(),
        ));
    }

    let resp: HookResponse = serde_json::from_str(resp_line.trim())?;
    if !resp.ok {
        return Err(EpochError::Other(
            resp.error
                .unwrap_or_else(|| "Unknown hook server error".to_string()),
        ));
    }
    Ok(resp)
}

pub fn run_hook_cli(action: HookCliAction) -> crate::Result<()> {
    #[cfg(not(unix))]
    {
        let _ = action;
        Err(EpochError::Other(
            "Epoch shell hooks are only supported on Unix platforms.".to_string(),
        ))
    }

    #[cfg(unix)]
    {
        let sock = std::env::var_os("EPOCH_SOCK")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                EpochError::Other(
                    "EPOCH_SOCK is not set; `__hook` must run inside an active `epoch shell` session."
                        .to_string(),
                )
            })?;
        let should_print_branch =
            matches!(action, HookCliAction::Post { .. } | HookCliAction::Sync);
        let resp = send_hook_request_to_socket(Path::new(&sock), action)?;
        if should_print_branch {
            if let Some(branch) = resp.branch {
                println!("{branch}");
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
struct SessionTempDir {
    path: PathBuf,
}

#[cfg(unix)]
impl SessionTempDir {
    fn new() -> crate::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        use std::sync::atomic::AtomicU64;

        static COUNTER: AtomicU64 = AtomicU64::new(0);

        let base = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..128 {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!("epoch-sh-{pid}-{n}"));
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(EpochError::Io(e)),
            }
        }
        Err(EpochError::Other(
            "Failed to create temporary directory for epoch shell session".to_string(),
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(unix)]
impl Drop for SessionTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(unix)]
fn shell_single_quote(s: &str) -> String {
    let escaped = s.replace('\'', "'\\''");
    format!("'{escaped}'")
}

pub fn run_shell_session(opts: ShellSessionOptions) -> crate::Result<i32> {
    if std::env::var("EPOCH_ACTIVE").ok().as_deref() == Some("1") {
        eprintln!(
            "Already inside an active epoch shell session (EPOCH_ACTIVE=1). Type 'exit' to leave."
        );
        return Ok(0);
    }

    #[cfg(not(unix))]
    {
        let _ = opts;
        Err(EpochError::Other(
            "Interactive `epoch shell` is only supported on Unix platforms.".to_string(),
        ))
    }

    #[cfg(unix)]
    {
        let cwd = std::env::current_dir()?;
        let (store, created) = EpochStore::open_or_init(&cwd)?;
        let state = store.state()?;
        let branch = state.active_branch.clone();
        let max_output_bytes = state.config.max_output_bytes;
        let redact = state.config.redact_secrets && !opts.no_redact;

        let temp_dir = SessionTempDir::new()?;

        let sock_path = temp_dir.path().join("epoch.sock");
        let epoch_bin = std::env::current_exe()?;

        let shell_kind = detect_shell(opts.shell.as_deref());
        let program = resolve_shell_program(opts.shell.as_deref(), shell_kind);

        let mut env_set = vec![
            (
                "EPOCH_BIN".to_string(),
                epoch_bin.to_string_lossy().into_owned(),
            ),
            (
                "EPOCH_SOCK".to_string(),
                sock_path.to_string_lossy().into_owned(),
            ),
            ("EPOCH_ACTIVE".to_string(), "1".to_string()),
            ("EPOCH_BRANCH".to_string(), branch.clone()),
        ];
        let mut env_remove = Vec::new();
        if opts.prompt {
            env_set.push(("EPOCH_PROMPT".to_string(), "1".to_string()));
        } else {
            env_remove.push("EPOCH_PROMPT".to_string());
        }

        let args = match shell_kind {
            ShellKind::Zsh => {
                let zdotdir = temp_dir.path().join("zdotdir");
                std::fs::create_dir_all(&zdotdir)?;
                let files = generate_zsh_hook_files();
                std::fs::write(zdotdir.join(".zshenv"), files.zshenv)?;
                std::fs::write(zdotdir.join(".zprofile"), files.zprofile)?;
                std::fs::write(zdotdir.join(".zshrc"), files.zshrc)?;
                std::fs::write(zdotdir.join(".zlogin"), files.zlogin)?;

                if let Some(orig_zdotdir) = std::env::var_os("ZDOTDIR").filter(|v| !v.is_empty()) {
                    env_set.push((
                        "EPOCH_ORIG_ZDOTDIR".to_string(),
                        orig_zdotdir.to_string_lossy().into_owned(),
                    ));
                } else {
                    env_remove.push("EPOCH_ORIG_ZDOTDIR".to_string());
                }

                let zdotdir_str = zdotdir.to_string_lossy().into_owned();
                env_set.push(("EPOCH_ZDOTDIR".to_string(), zdotdir_str.clone()));
                env_set.push(("ZDOTDIR".to_string(), zdotdir_str));
                Vec::new()
            }
            ShellKind::Bash => {
                let rcfile = temp_dir.path().join("bashrc");
                std::fs::write(&rcfile, generate_bash_rcfile())?;
                vec![
                    "--rcfile".to_string(),
                    rcfile.to_string_lossy().into_owned(),
                    "-i".to_string(),
                ]
            }
            ShellKind::Fish => {
                let fish_script = temp_dir.path().join("hook.fish");
                std::fs::write(&fish_script, generate_fish_script())?;
                let init_cmd = format!(
                    "source {}",
                    shell_single_quote(&fish_script.to_string_lossy())
                );
                vec!["-C".to_string(), init_cmd]
            }
        };

        let transcript = Arc::new(Mutex::new(PtyTranscript::new(max_output_bytes, redact)));
        let mut server = HookServer::start(sock_path, store, Arc::clone(&transcript))?;

        if created {
            eprintln!("Initialized .epoch/ in {}", cwd.display());
        }
        eprintln!("Entered epoch session [{branch}] — type 'exit' to leave");

        let cfg = PtyRunConfig {
            program,
            args,
            cwd,
            env_set,
            env_remove,
            max_output_bytes,
            redact,
        };

        let exit_res = crate::pty::run_pty_shell(&cfg, Arc::clone(&transcript));
        server.stop();
        drop(temp_dir);

        eprintln!("Left epoch session");
        exit_res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn detect_shell_handles_overrides_and_env_fallbacks() {
        assert_eq!(detect_shell(Some("zsh")), ShellKind::Zsh);
        assert_eq!(detect_shell(Some("/bin/zsh")), ShellKind::Zsh);
        assert_eq!(detect_shell(Some("ZSH")), ShellKind::Zsh);
        assert_eq!(detect_shell(Some("bash")), ShellKind::Bash);
        assert_eq!(detect_shell(Some("/usr/local/bin/bash")), ShellKind::Bash);
        assert_eq!(detect_shell(Some("fish")), ShellKind::Fish);
        assert_eq!(
            detect_shell(Some("/opt/homebrew/bin/fish")),
            ShellKind::Fish
        );
        assert_eq!(detect_shell(Some("/bin/sh")), ShellKind::Bash);

        assert_eq!(
            detect_shell_with_env(None, Some("/usr/bin/zsh")),
            ShellKind::Zsh
        );
        assert_eq!(
            detect_shell_with_env(None, Some("/usr/bin/fish")),
            ShellKind::Fish
        );
        assert_eq!(
            detect_shell_with_env(Some(""), Some("/usr/bin/zsh")),
            ShellKind::Zsh
        );
        assert_eq!(detect_shell_with_env(None, None), ShellKind::Bash);
        assert_eq!(
            detect_shell_with_env(None, Some("/bin/dash")),
            ShellKind::Bash
        );
    }

    #[test]
    fn should_skip_command_filters_builtins_epoch_and_whitespace() {
        assert!(should_skip_command(""));
        assert!(should_skip_command("   \t\n  "));
        assert!(should_skip_command("epoch"));
        assert!(should_skip_command("epoch status"));
        assert!(should_skip_command("  epoch log --all | head"));
        assert!(should_skip_command("cd"));
        assert!(should_skip_command("cd /tmp/work"));
        assert!(should_skip_command("pushd /tmp"));
        assert!(should_skip_command("popd"));
        assert!(should_skip_command("clear"));
        assert!(should_skip_command("reset"));
        assert!(should_skip_command("exit"));
        assert!(should_skip_command("exit 1"));
        assert!(should_skip_command("logout"));

        assert!(!should_skip_command("ls -la"));
        assert!(!should_skip_command("cargo test"));
        assert!(!should_skip_command("echo epoch"));
        assert!(!should_skip_command("epoch_tool --flag"));
        assert!(!should_skip_command("cd /tmp && touch created.txt"));
        assert!(!should_skip_command("clear; echo hi"));
    }

    #[test]
    fn zsh_hook_files_restore_zdotdir_capture_ec_and_skip_epoch() {
        let files = generate_zsh_hook_files();
        for f in [&files.zshenv, &files.zprofile, &files.zshrc, &files.zlogin] {
            assert!(f.contains("EPOCH_ORIG_ZDOTDIR"));
        }

        // Restores ZDOTDIR before sourcing user .zshrc
        let restore_idx = files
            .zshrc
            .find("export ZDOTDIR=\"$EPOCH_ORIG_ZDOTDIR\"")
            .expect("restores ZDOTDIR");
        let unset_idx = files.zshrc.find("unset ZDOTDIR").expect("unsets ZDOTDIR");
        let source_idx = files
            .zshrc
            .find("source \"$_epoch_orig/.zshrc\"")
            .expect("sources user .zshrc");
        assert!(restore_idx < source_idx);
        assert!(unset_idx < source_idx);

        // Captures local ec=$? first in precmd
        let precmd_body = files
            .zshrc
            .split("_epoch_precmd() {")
            .nth(1)
            .expect("precmd fn");
        assert!(precmd_body.trim_start().starts_with("local ec=$?"));

        assert!(files.zshrc.contains("add-zsh-hook preexec _epoch_preexec"));
        assert!(files.zshrc.contains("add-zsh-hook precmd _epoch_precmd"));
        assert!(files.zshrc.contains("__hook pre"));
        assert!(files.zshrc.contains("__hook post"));
        assert!(files.zshrc.contains("__hook sync"));
        assert!(files.zshrc.contains("[[ \"$first\" == \"epoch\" ]]"));
        assert!(files.zshrc.contains("EPOCH_PROMPT"));
        assert!(files.zshrc.contains("PROMPT_SUBST"));
        assert!(files.zshrc.contains("[epoch:$EPOCH_BRANCH]"));
    }

    #[test]
    fn bash_rcfile_captures_ec_uses_guards_and_skips_epoch() {
        let script = generate_bash_rcfile();
        assert!(script.contains("source \"$HOME/.bashrc\""));
        assert!(script.contains("PROMPT_COMMAND=\"_epoch_precmd\""));
        assert!(script.contains("trap '_epoch_debug_trap' DEBUG"));
        assert!(script.contains("_epoch_at_prompt"));
        assert!(script.contains("COMP_LINE"));

        let precmd_body = script.split("_epoch_precmd() {").nth(1).expect("precmd fn");
        assert!(precmd_body.trim_start().starts_with("local ec=$?"));

        assert!(script.contains("__hook pre"));
        assert!(script.contains("__hook post"));
        assert!(script.contains("__hook sync"));
        assert!(script.contains("[[ \"$first\" == \"epoch\" ]]"));
        assert!(script.contains("EPOCH_PROMPT"));
        assert!(script.contains("[epoch:$EPOCH_BRANCH]"));
    }

    #[test]
    fn fish_script_captures_status_wires_events_and_skips_epoch() {
        let script = generate_fish_script();
        assert!(script.contains("fish_preexec"));
        assert!(script.contains("function fish_prompt"));

        let prompt_body = script
            .split("function fish_prompt")
            .nth(1)
            .expect("fish_prompt fn");
        assert!(prompt_body.trim_start().starts_with("set -l ec $status"));

        assert!(script.contains("__hook pre"));
        assert!(script.contains("__hook post"));
        assert!(script.contains("__hook sync"));
        assert!(script.contains("test \"$first\" = \"epoch\""));
        assert!(script.contains("EPOCH_PROMPT"));
        assert!(script.contains("[epoch:$EPOCH_BRANCH]"));
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_pre_post_sync_roundtrip_records_step_and_branch() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        fs::write(root.join("base.txt"), "v0\n").unwrap();

        let (mut store, _) = EpochStore::init(root).unwrap();
        let transcript = Arc::new(Mutex::new(PtyTranscript::new(4096, true)));
        let sock_path = root.join("test_hook.sock");

        let mut server =
            HookServer::start(sock_path.clone(), store.clone(), Arc::clone(&transcript)).unwrap();

        // Simulate stale prompt text in PTY transcript before Pre
        transcript.lock().unwrap().feed(b"user@box:~/repo$ ");

        let pre_resp = send_hook_request_to_socket(
            &sock_path,
            HookCliAction::Pre {
                cmd: "echo v1 > created.txt".to_string(),
                cwd: root.to_path_buf(),
            },
        )
        .unwrap();
        assert!(pre_resp.ok);

        // Simulate command execution + output
        fs::write(root.join("created.txt"), "v1\n").unwrap();
        transcript.lock().unwrap().feed(b"created ok\n");

        let post_resp = send_hook_request_to_socket(
            &sock_path,
            HookCliAction::Post {
                exit_code: 0,
                cwd: root.to_path_buf(),
            },
        )
        .unwrap();
        assert!(post_resp.ok);
        assert_eq!(post_resp.branch.as_deref(), Some("main"));

        let step1 = store.load_step(1).unwrap();
        assert_eq!(step1.command.as_deref(), Some("echo v1 > created.txt"));
        assert_eq!(step1.exit_code, Some(0));
        assert_eq!(step1.stdout, "created ok\n");
        assert_eq!(step1.diff.added, 1);

        // Switch branch externally and verify Sync returns updated branch
        store.create_branch("feature", None, true).unwrap();
        let sync_resp = send_hook_request_to_socket(&sock_path, HookCliAction::Sync).unwrap();
        assert!(sync_resp.ok);
        assert_eq!(sync_resp.branch.as_deref(), Some("feature"));

        server.stop();
        assert!(!sock_path.exists());
    }
}
