//! Pure-Rust, zero-thread, signal-safe terminal line editor for the
//! interactive REPL (`#1193`).
//!
//! Active only on Unix TTY stdin when interactive and `UsingReadline` is
//! enabled (not `--no-readline`, not overridden by `ptr_R_ReadConsole`, and
//! not piped stdin). Restores original `termios` via an RAII guard on every
//! return, error, interrupt, or unwind.

use robigo_rtcore::Cx;

/// Outcome of reading a single line with the terminal line editor.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) enum LineEditResult {
    /// Complete line ending in `\n`.
    Line(Vec<u8>),
    /// End of file (Ctrl-D on an empty line or closed TTY).
    Eof,
    /// User interrupt (Ctrl-C / `SIGINT`).
    Interrupt,
    /// Terminal could not be placed in raw mode; caller should fall back to
    /// plain canonical `fgets`.
    Fallback,
}

/// Read one line from TTY fd 0 with line editing and history navigation.
#[cfg(unix)]
pub(crate) fn read_line_interactive(cx: &mut Cx, prompt: &[u8], history: &[String]) -> LineEditResult {
    unix::read_line_interactive(cx, prompt, history)
}

#[cfg(not(unix))]
pub(crate) fn read_line_interactive(_cx: &mut Cx, _prompt: &[u8], _history: &[String]) -> LineEditResult {
    LineEditResult::Fallback
}

#[cfg(unix)]
mod unix {
    use super::LineEditResult;
    use robigo_rtcore::Cx;

    /// RAII guard restoring stdin `termios` on drop (including early return,
    /// interrupt, or panic).
    struct RawModeGuard {
        fd: i32,
        orig: libc::termios,
    }

    impl RawModeGuard {
        #[allow(unsafe_code)]
        fn enter(fd: i32) -> Option<Self> {
            let mut orig: libc::termios = unsafe {
                // SAFETY: `termios` is a plain C struct initialized immediately by `tcgetattr`.
                std::mem::zeroed()
            };
            // SAFETY: `orig` is a valid mutable `libc::termios`.
            if unsafe { libc::tcgetattr(fd, &mut orig) } != 0 {
                return None;
            }
            let mut raw = orig;
            // Disable canonical line buffering, terminal echo, and extended input
            // processing while keeping `ISIG` (so Ctrl-C delivers SIGINT) and
            // `OPOST` (so `\n` maps to `\r\n` on output).
            raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::IEXTEN);
            raw.c_iflag &= !(libc::IXON | libc::ICRNL);
            raw.c_cc[libc::VMIN] = 1;
            raw.c_cc[libc::VTIME] = 0;
            // SAFETY: `raw` is a valid `libc::termios` derived from `orig`.
            if unsafe { libc::tcsetattr(fd, libc::TCSADRAIN, &raw) } != 0 {
                return None;
            }
            Some(Self { fd, orig })
        }
    }

    impl Drop for RawModeGuard {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            // SAFETY: `self.orig` was obtained from `tcgetattr(self.fd, ...)`.
            let _ = unsafe { libc::tcsetattr(self.fd, libc::TCSADRAIN, &self.orig) };
        }
    }

    struct Editor<'a> {
        prompt: &'a [u8],
        prompt_width: usize,
        buf: Vec<char>,
        cursor: usize,
        history: &'a [String],
        /// `None` when editing the fresh line; `Some(idx)` when viewing `history[idx]`.
        hist_pos: Option<usize>,
        /// Draft buffer saved when first stepping up into history.
        draft: Vec<char>,
    }

    impl<'a> Editor<'a> {
        fn new(prompt: &'a [u8], history: &'a [String]) -> Self {
            let prompt_str = String::from_utf8_lossy(prompt);
            let prompt_width = display_width(prompt_str.chars());
            Self { prompt, prompt_width, buf: Vec::new(), cursor: 0, history, hist_pos: None, draft: Vec::new() }
        }

        fn render(&self, cx: &Cx) {
            let mut out = Vec::with_capacity(self.prompt.len() + self.buf.len() * 2 + 24);
            // Move to column 0, write prompt + buffer, clear to end of line.
            out.push(b'\r');
            out.extend_from_slice(self.prompt);
            let mut tmp = [0u8; 4];
            for &ch in &self.buf {
                out.extend_from_slice(ch.encode_utf8(&mut tmp).as_bytes());
            }
            out.extend_from_slice(b"\x1b[K");
            // Reposition cursor to `prompt_width + width(buf[..cursor])` (1-based column).
            let col = self.prompt_width + display_width(self.buf[..self.cursor].iter().copied()) + 1;
            out.extend_from_slice(format!("\r\x1b[{col}G").as_bytes());
            cx.write_console_out(&out);
            cx.flush_console();
        }

        fn render_search(&self, cx: &Cx, query: &[char], matched: Option<&str>) {
            let q: String = query.iter().collect();
            let line = matched.unwrap_or("");
            let prefix = if matched.is_some() || query.is_empty() {
                format!("(reverse-i-search)`{q}': ")
            } else {
                format!("(failed reverse-i-search)`{q}': ")
            };
            let mut out = Vec::with_capacity(prefix.len() + line.len() + 16);
            out.push(b'\r');
            out.extend_from_slice(prefix.as_bytes());
            out.extend_from_slice(line.as_bytes());
            out.extend_from_slice(b"\x1b[K");
            cx.write_console_out(&out);
            cx.flush_console();
        }

        fn insert_char(&mut self, ch: char) {
            self.buf.insert(self.cursor, ch);
            self.cursor += 1;
        }

        fn backspace(&mut self) {
            if self.cursor > 0 {
                self.cursor -= 1;
                self.buf.remove(self.cursor);
            }
        }

        fn delete_at_cursor(&mut self) {
            if self.cursor < self.buf.len() {
                self.buf.remove(self.cursor);
            }
        }

        fn kill_to_end(&mut self) {
            self.buf.truncate(self.cursor);
        }

        fn kill_to_start(&mut self) {
            self.buf.drain(..self.cursor);
            self.cursor = 0;
        }

        fn kill_prev_word(&mut self) {
            if self.cursor == 0 {
                return;
            }
            let mut i = self.cursor;
            while i > 0 && self.buf[i - 1].is_whitespace() {
                i -= 1;
            }
            while i > 0 && !self.buf[i - 1].is_whitespace() {
                i -= 1;
            }
            self.buf.drain(i..self.cursor);
            self.cursor = i;
        }

        fn history_prev(&mut self) {
            if self.history.is_empty() {
                return;
            }
            let next_idx = match self.hist_pos {
                None => {
                    self.draft = self.buf.clone();
                    self.history.len() - 1
                }
                Some(0) => return,
                Some(i) => i - 1,
            };
            self.hist_pos = Some(next_idx);
            self.buf = self.history[next_idx].chars().collect();
            self.cursor = self.buf.len();
        }

        fn history_next(&mut self) {
            let Some(i) = self.hist_pos else {
                return;
            };
            if i + 1 < self.history.len() {
                let next_idx = i + 1;
                self.hist_pos = Some(next_idx);
                self.buf = self.history[next_idx].chars().collect();
            } else {
                self.hist_pos = None;
                self.buf = std::mem::take(&mut self.draft);
            }
            self.cursor = self.buf.len();
        }

        fn finish_line(&self) -> Vec<u8> {
            let mut out = String::with_capacity(self.buf.len() + 1);
            for &ch in &self.buf {
                out.push(ch);
            }
            out.push('\n');
            out.into_bytes()
        }
    }

    fn display_width(chars: impl Iterator<Item = char>) -> usize {
        chars.map(|c| robigo_text::ri18n_wcwidth(c as u32).max(0) as usize).sum()
    }

    /// Read one byte from fd 0 while observing `SIGINT` via `wait_readable_or`.
    fn read_byte_interruptible(cx: &mut Cx) -> ByteRead {
        if cx.take_user_interrupt() {
            return ByteRead::Interrupt;
        }
        loop {
            match robigo_rtcore::clib::wait_readable_or(0, || cx.take_user_interrupt()) {
                Ok(robigo_rtcore::clib::Ready::Interrupt) => return ByteRead::Interrupt,
                Ok(robigo_rtcore::clib::Ready::Input) => {}
                Err(_) => return ByteRead::Eof,
            }
            let mut b = [0u8; 1];
            match robigo_rtcore::clib::read_fd(0, &mut b) {
                Ok(0) => return ByteRead::Eof,
                Ok(_) => return ByteRead::Byte(b[0]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    if cx.take_user_interrupt() {
                        return ByteRead::Interrupt;
                    }
                    continue;
                }
                Err(_) => return ByteRead::Eof,
            }
        }
    }

    /// Poll fd 0 with a short timeout for follow-up bytes of an ESC sequence.
    #[allow(unsafe_code)]
    fn read_esc_byte_timeout(timeout_ms: i32) -> Option<u8> {
        let mut pfd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
        // SAFETY: `pfd` is a single valid `pollfd` struct.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc <= 0 || (pfd.revents & libc::POLLIN) == 0 {
            return None;
        }
        let mut b = [0u8; 1];
        match robigo_rtcore::clib::read_fd(0, &mut b) {
            Ok(1) => Some(b[0]),
            _ => None,
        }
    }

    enum ByteRead {
        Byte(u8),
        Eof,
        Interrupt,
    }

    /// Decode a UTF-8 character starting with lead byte `first`.
    fn read_utf8_char(cx: &mut Cx, first: u8) -> Option<char> {
        if first < 0x80 {
            return Some(first as char);
        }
        let expected = if first & 0xE0 == 0xC0 {
            2
        } else if first & 0xF0 == 0xE0 {
            3
        } else if first & 0xF8 == 0xF0 {
            4
        } else {
            return None;
        };
        let mut bytes = [first, 0, 0, 0];
        for slot in &mut bytes[1..expected] {
            match read_byte_interruptible(cx) {
                ByteRead::Byte(b) => *slot = b,
                ByteRead::Eof | ByteRead::Interrupt => return None,
            }
        }
        std::str::from_utf8(&bytes[..expected]).ok().and_then(|s| s.chars().next())
    }

    /// Find the newest history entry at or before `start_from` containing `needle`.
    fn find_reverse_match(history: &[String], needle: &str, start_from: usize) -> Option<usize> {
        if history.is_empty() {
            return None;
        }
        let hi = start_from.min(history.len() - 1);
        (0..=hi).rev().find(|&i| history[i].contains(needle))
    }

    /// Incremental reverse history search (`Ctrl-R`).
    /// Returns `Some(LineEditResult)` if Enter/Ctrl-C/EOF ended the line, or
    /// `None` if search exited back to normal line editing.
    fn reverse_search(cx: &mut Cx, ed: &mut Editor<'_>) -> Option<LineEditResult> {
        let saved_buf = ed.buf.clone();
        let saved_cursor = ed.cursor;
        let mut query: Vec<char> = Vec::new();
        let mut search_from = ed.history.len().saturating_sub(1);
        let mut match_idx: Option<usize> = (!ed.history.is_empty()).then_some(search_from);
        ed.render_search(cx, &query, match_idx.map(|i| ed.history[i].as_str()));

        loop {
            match read_byte_interruptible(cx) {
                ByteRead::Interrupt => {
                    cx.write_console_out(b"\n");
                    cx.flush_console();
                    return Some(LineEditResult::Interrupt);
                }
                ByteRead::Eof => {
                    return Some(LineEditResult::Eof);
                }
                ByteRead::Byte(b) => match b {
                    b'\r' | b'\n' => {
                        if let Some(i) = match_idx {
                            ed.buf = ed.history[i].chars().collect();
                            ed.cursor = ed.buf.len();
                        }
                        ed.render(cx);
                        cx.write_console_out(b"\n");
                        cx.flush_console();
                        return Some(LineEditResult::Line(ed.finish_line()));
                    }
                    // Ctrl-C
                    0x03 => {
                        cx.write_console_out(b"\n");
                        cx.flush_console();
                        return Some(LineEditResult::Interrupt);
                    }
                    // Ctrl-G: abort search and restore buffer
                    0x07 => {
                        ed.buf = saved_buf;
                        ed.cursor = saved_cursor;
                        ed.render(cx);
                        return None;
                    }
                    // Ctrl-R again: search older entries
                    0x12 => {
                        if let Some(cur) = match_idx
                            && cur > 0
                        {
                            let needle: String = query.iter().collect();
                            if let Some(older) = find_reverse_match(ed.history, &needle, cur - 1) {
                                match_idx = Some(older);
                                search_from = older;
                            }
                        }
                        ed.render_search(cx, &query, match_idx.map(|i| ed.history[i].as_str()));
                    }
                    // Backspace
                    0x7f | 0x08 => {
                        query.pop();
                        search_from = ed.history.len().saturating_sub(1);
                        let needle: String = query.iter().collect();
                        match_idx = if query.is_empty() {
                            (!ed.history.is_empty()).then_some(search_from)
                        } else {
                            find_reverse_match(ed.history, &needle, search_from)
                        };
                        ed.render_search(cx, &query, match_idx.map(|i| ed.history[i].as_str()));
                    }
                    // ESC: accept match into editor and exit search
                    0x1b => {
                        // Drain optional arrow sequence bytes if sent right after ESC.
                        if read_esc_byte_timeout(20) == Some(b'[') {
                            let _ = read_esc_byte_timeout(20);
                        }
                        if let Some(i) = match_idx {
                            ed.buf = ed.history[i].chars().collect();
                            ed.cursor = ed.buf.len();
                        }
                        ed.render(cx);
                        return None;
                    }
                    b if b >= 0x20 => {
                        if let Some(ch) = read_utf8_char(cx, b) {
                            query.push(ch);
                            let needle: String = query.iter().collect();
                            match_idx = find_reverse_match(ed.history, &needle, search_from);
                            ed.render_search(cx, &query, match_idx.map(|i| ed.history[i].as_str()));
                        }
                    }
                    _ => {
                        if let Some(i) = match_idx {
                            ed.buf = ed.history[i].chars().collect();
                            ed.cursor = ed.buf.len();
                        }
                        ed.render(cx);
                        return None;
                    }
                },
            }
        }
    }

    pub(super) fn read_line_interactive(cx: &mut Cx, prompt: &[u8], history: &[String]) -> LineEditResult {
        let Some(_guard) = RawModeGuard::enter(0) else {
            return LineEditResult::Fallback;
        };
        let mut ed = Editor::new(prompt, history);
        ed.render(cx);

        loop {
            match read_byte_interruptible(cx) {
                ByteRead::Interrupt => {
                    cx.write_console_out(b"\n");
                    cx.flush_console();
                    return LineEditResult::Interrupt;
                }
                ByteRead::Eof => {
                    if ed.buf.is_empty() {
                        return LineEditResult::Eof;
                    }
                    cx.write_console_out(b"\n");
                    cx.flush_console();
                    return LineEditResult::Line(ed.finish_line());
                }
                ByteRead::Byte(b) => match b {
                    // Enter (\r or \n)
                    b'\r' | b'\n' => {
                        ed.cursor = ed.buf.len();
                        ed.render(cx);
                        cx.write_console_out(b"\n");
                        cx.flush_console();
                        return LineEditResult::Line(ed.finish_line());
                    }
                    // Ctrl-C (if ISIG was disabled in the PTY)
                    0x03 => {
                        cx.write_console_out(b"\n");
                        cx.flush_console();
                        return LineEditResult::Interrupt;
                    }
                    // Ctrl-D: EOF on empty line, forward-delete otherwise
                    0x04 => {
                        if ed.buf.is_empty() {
                            return LineEditResult::Eof;
                        }
                        ed.delete_at_cursor();
                        ed.render(cx);
                    }
                    // Ctrl-A: Home
                    0x01 => {
                        ed.cursor = 0;
                        ed.render(cx);
                    }
                    // Ctrl-E: End
                    0x05 => {
                        ed.cursor = ed.buf.len();
                        ed.render(cx);
                    }
                    // Ctrl-B: Left
                    0x02 => {
                        if ed.cursor > 0 {
                            ed.cursor -= 1;
                            ed.render(cx);
                        }
                    }
                    // Ctrl-F: Right
                    0x06 => {
                        if ed.cursor < ed.buf.len() {
                            ed.cursor += 1;
                            ed.render(cx);
                        }
                    }
                    // Backspace (DEL / Ctrl-H)
                    0x7f | 0x08 => {
                        ed.backspace();
                        ed.render(cx);
                    }
                    // Ctrl-K: kill to end
                    0x0b => {
                        ed.kill_to_end();
                        ed.render(cx);
                    }
                    // Ctrl-U: kill to start
                    0x15 => {
                        ed.kill_to_start();
                        ed.render(cx);
                    }
                    // Ctrl-W: kill previous word
                    0x17 => {
                        ed.kill_prev_word();
                        ed.render(cx);
                    }
                    // Ctrl-L: clear screen and redraw
                    0x0c => {
                        cx.write_console_out(b"\x1b[2J\x1b[H");
                        ed.render(cx);
                    }
                    // Ctrl-P: previous history
                    0x10 => {
                        ed.history_prev();
                        ed.render(cx);
                    }
                    // Ctrl-N: next history
                    0x0e => {
                        ed.history_next();
                        ed.render(cx);
                    }
                    // Ctrl-R: reverse incremental search
                    0x12 => {
                        if let Some(res) = reverse_search(cx, &mut ed) {
                            return res;
                        }
                    }
                    // Tab: preserve pasted indentation
                    b'\t' => {
                        ed.insert_char('\t');
                        ed.render(cx);
                    }
                    // ESC sequences (CSI `\x1b[...` and SS3 `\x1bO...`)
                    0x1b => {
                        let Some(b1) = read_esc_byte_timeout(50) else {
                            continue;
                        };
                        match b1 {
                            b'[' => {
                                let Some(b2) = read_esc_byte_timeout(50) else {
                                    continue;
                                };
                                match b2 {
                                    b'A' => ed.history_prev(),
                                    b'B' => ed.history_next(),
                                    b'C' => {
                                        if ed.cursor < ed.buf.len() {
                                            ed.cursor += 1;
                                        }
                                    }
                                    b'D' => {
                                        if ed.cursor > 0 {
                                            ed.cursor -= 1;
                                        }
                                    }
                                    b'H' => ed.cursor = 0,
                                    b'F' => ed.cursor = ed.buf.len(),
                                    b'1' | b'3' | b'4' | b'7' | b'8' => {
                                        // Consume trailing `~` (e.g. `\x1b[3~` Delete, `\x1b[1~` Home, `\x1b[4~` End)
                                        let tilde = read_esc_byte_timeout(50);
                                        if tilde == Some(b'~') {
                                            match b2 {
                                                b'1' | b'7' => ed.cursor = 0,
                                                b'3' => ed.delete_at_cursor(),
                                                b'4' | b'8' => ed.cursor = ed.buf.len(),
                                                _ => {}
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                                ed.render(cx);
                            }
                            b'O' => {
                                if let Some(b2) = read_esc_byte_timeout(50) {
                                    match b2 {
                                        b'H' => ed.cursor = 0,
                                        b'F' => ed.cursor = ed.buf.len(),
                                        _ => {}
                                    }
                                    ed.render(cx);
                                }
                            }
                            _ => {}
                        }
                    }
                    // Printable ASCII or UTF-8 lead byte
                    b if b >= 0x20 => {
                        if let Some(ch) = read_utf8_char(cx, b) {
                            ed.insert_char(ch);
                            ed.render(cx);
                        }
                    }
                    _ => {}
                },
            }
        }
    }
}
