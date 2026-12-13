use crate::error::EpochError;
use crate::redact::Redactor;
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use vte::{Params, Parser, Perform};

const MAX_VIRTUAL_COLS: usize = 4096;
const MAX_CURSOR_DOWN_EXTEND: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptSnapshot {
    pub output: String,
    pub truncated: bool,
    pub interactive_tui: bool,
}

#[derive(Debug)]
struct TranscriptState {
    lines: Vec<Vec<char>>,
    cursor_row: usize,
    cursor_col: usize,
    alt_screen: bool,
    interactive_tui: bool,
}

impl Default for TranscriptState {
    fn default() -> Self {
        Self {
            lines: vec![Vec::new()],
            cursor_row: 0,
            cursor_col: 0,
            alt_screen: false,
            interactive_tui: false,
        }
    }
}

impl TranscriptState {
    fn reset_buffer(&mut self) {
        self.lines.clear();
        self.lines.push(Vec::new());
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.interactive_tui = false;
    }

    fn ensure_row(&mut self, row: usize) {
        while self.lines.len() <= row {
            self.lines.push(Vec::new());
        }
    }

    fn put_char(&mut self, ch: char) {
        self.ensure_row(self.cursor_row);
        let line = &mut self.lines[self.cursor_row];
        if self.cursor_col > line.len() {
            line.resize(self.cursor_col, ' ');
        }
        if self.cursor_col == line.len() {
            line.push(ch);
        } else {
            line[self.cursor_col] = ch;
        }
        self.cursor_col = self.cursor_col.saturating_add(1).min(MAX_VIRTUAL_COLS);
    }

    fn render(&self) -> String {
        let mut out = String::new();
        for (idx, line) in self.lines.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            for &ch in line {
                out.push(ch);
            }
        }
        out
    }
}

fn first_csi_param(params: &Params, default: u16) -> u16 {
    params
        .iter()
        .next()
        .and_then(|sub| sub.first().copied())
        .unwrap_or(default)
}

fn csi_count(params: &Params) -> usize {
    let val = first_csi_param(params, 1);
    if val == 0 {
        1
    } else {
        val as usize
    }
}

impl Perform for TranscriptState {
    fn print(&mut self, c: char) {
        if self.alt_screen || c == '\x7f' {
            return;
        }
        self.put_char(c);
    }

    fn execute(&mut self, byte: u8) {
        if self.alt_screen {
            return;
        }
        match byte {
            b'\n' | 0x0B | 0x0C => {
                self.cursor_row = self.cursor_row.saturating_add(1);
                self.ensure_row(self.cursor_row);
                self.cursor_col = 0;
            }
            b'\r' => {
                self.cursor_col = 0;
            }
            0x08 => {
                self.cursor_col = self.cursor_col.saturating_sub(1);
            }
            b'\t' => {
                self.put_char('\t');
            }
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if intermediates == b"?" && !ignore {
            for param in params.iter() {
                if let Some(&mode) = param.first() {
                    if matches!(mode, 1049 | 1047 | 47) {
                        match action {
                            'h' => {
                                self.alt_screen = true;
                                self.interactive_tui = true;
                            }
                            'l' => {
                                self.alt_screen = false;
                            }
                            _ => {}
                        }
                    }
                }
            }
            return;
        }

        if self.alt_screen || !intermediates.is_empty() || ignore {
            return;
        }

        match action {
            'K' => {
                self.ensure_row(self.cursor_row);
                let mode = first_csi_param(params, 0);
                let line = &mut self.lines[self.cursor_row];
                match mode {
                    0 => {
                        if self.cursor_col < line.len() {
                            line.truncate(self.cursor_col);
                        }
                    }
                    1 => {
                        let count = self.cursor_col.saturating_add(1);
                        for ch in line.iter_mut().take(count) {
                            *ch = ' ';
                        }
                    }
                    2 => {
                        line.clear();
                    }
                    _ => {}
                }
            }
            'A' => {
                let n = csi_count(params);
                self.cursor_row = self.cursor_row.saturating_sub(n);
            }
            'B' => {
                let n = csi_count(params);
                let max_row = self.lines.len().saturating_add(MAX_CURSOR_DOWN_EXTEND);
                self.cursor_row = self.cursor_row.saturating_add(n).min(max_row);
                self.ensure_row(self.cursor_row);
            }
            'C' => {
                let n = csi_count(params);
                self.cursor_col = self.cursor_col.saturating_add(n).min(MAX_VIRTUAL_COLS);
            }
            'D' => {
                let n = csi_count(params);
                self.cursor_col = self.cursor_col.saturating_sub(n);
            }
            'G' => {
                let col1 = csi_count(params);
                self.cursor_col = col1.saturating_sub(1).min(MAX_VIRTUAL_COLS);
            }
            _ => {}
        }
    }
}

pub struct PtyTranscript {
    parser: Parser,
    state: TranscriptState,
    redactor: Redactor,
    max_output_bytes: usize,
    last_activity: Instant,
}

impl PtyTranscript {
    pub fn new(max_output_bytes: usize, redact: bool) -> Self {
        Self {
            parser: Parser::new(),
            state: TranscriptState::default(),
            redactor: Redactor::new(redact),
            max_output_bytes,
            last_activity: Instant::now(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.last_activity = Instant::now();
        self.parser.advance(&mut self.state, bytes);
    }

    pub fn last_activity(&self) -> Instant {
        self.last_activity
    }

    pub fn drain_segment(&mut self) -> TranscriptSnapshot {
        let raw = self.state.render();
        let redacted = self.redactor.redact(&raw);
        let (output, truncated) = truncate_utf8_bytes(redacted, self.max_output_bytes);
        let interactive_tui = self.state.interactive_tui;
        self.state.reset_buffer();

        TranscriptSnapshot {
            output,
            truncated,
            interactive_tui,
        }
    }

    pub fn finish(&mut self) -> TranscriptSnapshot {
        self.drain_segment()
    }
}

fn truncate_utf8_bytes(mut text: String, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    (text, true)
}

#[derive(Debug, Clone)]
pub struct PtyRunConfig {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env_set: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    pub max_output_bytes: usize,
    pub redact: bool,
}

struct RawModeGuard {
    enabled: bool,
}

impl RawModeGuard {
    fn enter_if_tty() -> Self {
        let enabled =
            std::io::stdin().is_terminal() && crossterm::terminal::enable_raw_mode().is_ok();
        Self { enabled }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.enabled {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

fn current_pty_size() -> PtySize {
    let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
    PtySize {
        rows: rows.max(1),
        cols: cols.max(1),
        pixel_width: 0,
        pixel_height: 0,
    }
}

#[cfg(unix)]
struct ShutdownPipe {
    read_fd: std::os::unix::io::OwnedFd,
    write_fd: Option<std::os::unix::io::OwnedFd>,
}

#[cfg(unix)]
impl ShutdownPipe {
    fn new() -> crate::Result<Self> {
        use std::os::unix::io::FromRawFd;

        let mut fds = [0 as libc::c_int; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(EpochError::Io(std::io::Error::last_os_error()));
        }
        let read_fd = unsafe { std::os::unix::io::OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { std::os::unix::io::OwnedFd::from_raw_fd(fds[1]) };
        Ok(Self {
            read_fd,
            write_fd: Some(write_fd),
        })
    }
}

#[cfg(unix)]
fn spawn_stdin_forwarder(
    mut master_writer: Box<dyn Write + Send>,
    shutdown_read: std::os::unix::io::OwnedFd,
) -> Option<std::thread::JoinHandle<()>> {
    use std::os::unix::io::AsRawFd;

    Some(std::thread::spawn(move || {
        let stdin_fd = libc::STDIN_FILENO;
        let shutdown_fd = shutdown_read.as_raw_fd();
        let mut fds = [
            libc::pollfd {
                fd: stdin_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: shutdown_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let mut buf = [0u8; 4096];

        loop {
            fds[0].revents = 0;
            fds[1].revents = 0;
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            if rc < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }

            if fds[1].revents != 0 {
                break;
            }

            if (fds[0].revents & libc::POLLIN) != 0 {
                let n = unsafe { libc::read(stdin_fd, buf.as_mut_ptr().cast(), buf.len()) };
                if n < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if n == 0 {
                    break;
                }
                if master_writer.write_all(&buf[..n as usize]).is_err() {
                    break;
                }
                let _ = master_writer.flush();
            } else if (fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                break;
            }
        }
    }))
}

#[cfg(not(unix))]
fn spawn_stdin_forwarder_non_unix(mut master_writer: Box<dyn Write + Send>) {
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 4096];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if master_writer.write_all(&buf[..n]).is_err() {
                        break;
                    }
                    let _ = master_writer.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });
}

#[cfg(unix)]
fn spawn_sigwinch_handler(
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
) -> Option<(signal_hook::iterator::Handle, std::thread::JoinHandle<()>)> {
    let mut signals = signal_hook::iterator::Signals::new([signal_hook::consts::SIGWINCH]).ok()?;
    let handle = signals.handle();
    let thread = std::thread::spawn(move || {
        for _ in &mut signals {
            if let Ok(m) = master.lock() {
                let _ = m.resize(current_pty_size());
            }
        }
    });
    Some((handle, thread))
}

pub fn run_pty_shell(
    cfg: &PtyRunConfig,
    transcript: Arc<Mutex<PtyTranscript>>,
) -> crate::Result<i32> {
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(current_pty_size())
        .map_err(|e| EpochError::CommandFailed(format!("Failed to open PTY: {e}")))?;

    let mut cmd = CommandBuilder::new(&cfg.program);
    cmd.args(&cfg.args);
    cmd.cwd(&cfg.cwd);
    for key in &cfg.env_remove {
        cmd.env_remove(key);
    }
    for (key, value) in &cfg.env_set {
        cmd.env(key, value);
    }

    let raw_guard = RawModeGuard::enter_if_tty();

    let mut child = pair.slave.spawn_command(cmd).map_err(|e| {
        EpochError::CommandFailed(format!("Failed to execute `{}`: {e}", cfg.program))
    })?;
    drop(pair.slave);

    let mut master_reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| EpochError::CommandFailed(format!("Failed to clone PTY reader: {e}")))?;
    let master_writer = pair
        .master
        .take_writer()
        .map_err(|e| EpochError::CommandFailed(format!("Failed to take PTY writer: {e}")))?;

    let master = Arc::new(Mutex::new(pair.master));

    #[cfg(unix)]
    let sigwinch = spawn_sigwinch_handler(Arc::clone(&master));

    #[cfg(unix)]
    let (mut shutdown_pipe, stdin_thread) = {
        let pipe = ShutdownPipe::new()?;
        let read_fd = pipe.read_fd;
        let write_fd = pipe.write_fd;
        let thread = spawn_stdin_forwarder(master_writer, read_fd);
        (ShutdownWriteGuard { write_fd }, thread)
    };

    #[cfg(not(unix))]
    spawn_stdin_forwarder_non_unix(master_writer);

    let transcript_tap = Arc::clone(&transcript);
    let reader_thread = std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match master_reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let chunk = &buf[..n];
                    {
                        let mut stdout = std::io::stdout().lock();
                        let _ = stdout.write_all(chunk);
                        let _ = stdout.flush();
                    }
                    transcript_tap.lock().unwrap().feed(chunk);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });

    let wait_res = child.wait();

    #[cfg(unix)]
    {
        shutdown_pipe.signal();
        if let Some(handle) = stdin_thread {
            let _ = handle.join();
        }
        if let Some((sig_handle, sig_thread)) = sigwinch {
            sig_handle.close();
            let _ = sig_thread.join();
        }
    }

    let _ = reader_thread.join();
    drop(master);
    drop(raw_guard);

    let status = wait_res?;
    if status.success() {
        Ok(0)
    } else {
        let code = status.exit_code();
        if code == 0 {
            Ok(1)
        } else {
            Ok(i32::try_from(code).unwrap_or(1))
        }
    }
}

#[cfg(unix)]
struct ShutdownWriteGuard {
    write_fd: Option<std::os::unix::io::OwnedFd>,
}

#[cfg(unix)]
impl ShutdownWriteGuard {
    fn signal(&mut self) {
        use std::os::unix::io::AsRawFd;

        if let Some(write_fd) = self.write_fd.take() {
            let byte = [1u8];
            let _ = unsafe { libc::write(write_fd.as_raw_fd(), byte.as_ptr().cast(), 1) };
            drop(write_fd);
        }
    }
}

#[cfg(unix)]
impl Drop for ShutdownWriteGuard {
    fn drop(&mut self) {
        self.signal();
    }
}

pub fn run_pty_command(
    command: &[String],
    use_shell: bool,
    cwd: &Path,
    max_output_bytes: usize,
    redact: bool,
) -> crate::Result<(i32, TranscriptSnapshot)> {
    if command.is_empty() {
        return Err(EpochError::CommandFailed(
            "No command specified".to_string(),
        ));
    }

    let (program, args) = if use_shell {
        let joined = command.join(" ");
        #[cfg(windows)]
        {
            ("cmd".to_string(), vec!["/C".to_string(), joined])
        }
        #[cfg(not(windows))]
        {
            ("sh".to_string(), vec!["-c".to_string(), joined])
        }
    } else {
        (command[0].clone(), command[1..].to_vec())
    };

    let cfg = PtyRunConfig {
        program,
        args,
        cwd: cwd.to_path_buf(),
        env_set: Vec::new(),
        env_remove: Vec::new(),
        max_output_bytes,
        redact,
    };

    let transcript = Arc::new(Mutex::new(PtyTranscript::new(max_output_bytes, redact)));
    let exit_code = run_pty_shell(&cfg, Arc::clone(&transcript))?;
    let snap = transcript.lock().unwrap().finish();
    Ok((exit_code, snap))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ansi_sgr_colors_and_preserves_tabs_and_utf8() {
        let mut t = PtyTranscript::new(4096, false);
        t.feed(b"\x1b[31merror:\x1b[0m \x1b[1;34mmain.rs\x1b[0m\t");
        // Split a 3-byte UTF-8 character ('€' = E2 82 AC) and an escape sequence across feeds
        t.feed(&[0xE2, 0x82]);
        t.feed(&[0xAC, b' ', 0x1B]);
        t.feed(b"[32mok\x1b[0m\n");

        let snap = t.finish();
        assert_eq!(snap.output, "error: main.rs\t€ ok\n");
        assert!(!snap.truncated);
        assert!(!snap.interactive_tui);
    }

    #[test]
    fn collapses_cr_backspace_and_csi_k_progress_bars() {
        let mut t = PtyTranscript::new(4096, false);
        t.feed(b"Downloading 10%\rDownloading 50%\rDownloading 100%\n");
        t.feed(b"abcdef\rxy\x1b[K\n");
        t.feed(b"abcdef\x1b[3G\x1b[1K\n");
        t.feed(b"stale content\x1b[2K\rfresh\n");
        t.feed(b"ab\x08c\n");

        let snap = t.finish();
        assert_eq!(snap.output, "Downloading 100%\nxy\n   def\nfresh\nac\n");
        assert!(!snap.interactive_tui);
    }

    #[test]
    fn handles_cursor_movement_csi_a_b_c_d_g_for_spinners() {
        let mut t = PtyTranscript::new(4096, false);
        t.feed(b"step 1: pending\nstep 2: pending\n");
        t.feed(b"\x1b[2A\x1b[9Gdone   \x1b[B\x1b[9Gdone   \n");
        t.feed(b"hi\x1b[3Cthere\x1b[5D!\n");

        let snap = t.finish();
        assert_eq!(
            snap.output,
            "step 1: done   \nstep 2: done   \nhi   !here\n"
        );
    }

    #[test]
    fn suppresses_alt_screen_1049_and_resumes_after_exit() {
        let mut t = PtyTranscript::new(4096, false);
        t.feed(b"before\n");
        t.feed(b"\x1b[?1049h\x1b[2J\x1b[1;1H~ NVIM REDRAW SPAM\n~ line 2\x1b[?1049l");
        t.feed(b"after\n");

        let snap = t.finish();
        assert_eq!(snap.output, "before\nafter\n");
        assert!(snap.interactive_tui);
    }

    #[test]
    fn suppresses_alt_screen_1047_and_47() {
        let mut t1047 = PtyTranscript::new(4096, false);
        t1047.feed(b"pre\n\x1b[?1047hhtop cpu 99%\x1b[?1047lpost\n");
        let s1047 = t1047.finish();
        assert_eq!(s1047.output, "pre\npost\n");
        assert!(s1047.interactive_tui);

        let mut t47 = PtyTranscript::new(4096, false);
        t47.feed(b"pre\n\x1b[?47hbtop tui\x1b[?47lpost\n");
        let s47 = t47.finish();
        assert_eq!(s47.output, "pre\npost\n");
        assert!(s47.interactive_tui);
    }

    #[test]
    fn discards_unknown_kitty_apc_osc8_dcs_and_decrqm() {
        let mut t = PtyTranscript::new(4096, false);
        // Kitty graphics APC
        t.feed(b"\x1b_Ga=T,f=100,s=10,v=10;iVBORw0KGgo=\x1b\\");
        // OSC 8 hyperlink and OSC 2 window title
        t.feed(b"\x1b]2;Window Title\x07");
        t.feed(b"\x1b]8;;https://example.com\x07click here\x1b]8;;\x07 ");
        // DECRQM (including querying 1049 — must NOT flip interactive_tui)
        t.feed(b"\x1b[?2026$p\x1b[?1049$p");
        // DCS sequence
        t.feed(b"\x1bP1$r0 q\x1b\\");
        // Kitty keyboard / private CSI sequences
        t.feed(b"\x1b[>1u\x1b[?u\x1b[<u");
        // OSC terminated with ST (\x1b\\)
        t.feed(b"\x1b]133;A\x1b\\ok\n");

        let snap = t.finish();
        assert_eq!(snap.output, "click here ok\n");
        assert!(!snap.interactive_tui);
    }

    #[test]
    fn drain_segment_resets_buffer_and_preserves_parser_across_commands() {
        let mut t = PtyTranscript::new(4096, false);
        let t0 = t.last_activity();

        t.feed(b"echo 1\n\x1b[?1049hvim screen\x1b[?1049l");
        assert!(t.last_activity() >= t0);
        let seg1 = t.drain_segment();
        assert_eq!(seg1.output, "echo 1\n");
        assert!(seg1.interactive_tui);

        // Split an escape sequence across segment boundary? No, across feed calls within seg2,
        // and verify seg2 resets interactive_tui and line buffer cleanly.
        t.feed(b"cmd2 \x1b[");
        t.feed(b"32mok\x1b[0m\n");
        let seg2 = t.drain_segment();
        assert_eq!(seg2.output, "cmd2 ok\n");
        assert!(!seg2.interactive_tui);

        // Empty drain returns empty snapshot
        let seg3 = t.finish();
        assert_eq!(seg3.output, "");
        assert!(!seg3.interactive_tui);
        assert!(!seg3.truncated);
    }

    #[test]
    fn redacts_secrets_and_truncates_utf8_safely() {
        let mut redacted = PtyTranscript::new(4096, true);
        redacted.feed(b"\x1b[32mtoken=ghp_1234567890abcdef1234567890abcdef1234\x1b[0m\n");
        let snap = redacted.finish();
        assert_eq!(snap.output, "token=[REDACTED]\n");
        assert!(!snap.truncated);

        let mut raw = PtyTranscript::new(4096, false);
        raw.feed(b"token=ghp_1234567890abcdef1234567890abcdef1234\n");
        assert_eq!(
            raw.finish().output,
            "token=ghp_1234567890abcdef1234567890abcdef1234\n"
        );

        // 3-byte UTF-8 chars: "€€€" = 9 bytes; max 4 bytes -> "€" (3 bytes)
        let mut capped = PtyTranscript::new(4, false);
        capped.feed("€€€".as_bytes());
        let cap_snap = capped.finish();
        assert_eq!(cap_snap.output, "€");
        assert!(cap_snap.truncated);
    }

    #[test]
    fn run_pty_command_propagates_exit_code_and_rejects_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = run_pty_command(&[], false, dir.path(), 4096, true).unwrap_err();
        assert!(matches!(err, EpochError::CommandFailed(_)));

        let (code, snap) = run_pty_command(
            &["sh".to_string(), "-c".to_string(), "exit 7".to_string()],
            false,
            dir.path(),
            4096,
            true,
        )
        .expect("pty command runs");
        assert_eq!(code, 7);
        assert!(!snap.interactive_tui);
    }
}
