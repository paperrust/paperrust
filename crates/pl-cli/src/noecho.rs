//! Hidden terminal input for passwords (PR-310), the counterpart of Python's `getpass`.
//!
//! upstream: django/contrib/auth/management/commands/createsuperuser.py, changepassword.py use
//! `getpass.getpass()` (termios `ECHO` off, restored in `finally`). Here: [`EchoOff`] switches the
//! echo of the terminal off and restores the previous mode when dropped (normal return, error,
//! panic). Ctrl-C does not unwind, so a watcher restores the mode before the process ends.
//! Without a terminal on stdin (pipe, file) nothing is changed.

use std::io::IsTerminal;
use std::sync::Mutex;

/// Terminal mode to restore; `Some` only while the echo is switched off.
static SAVED: Mutex<Option<imp::Saved>> = Mutex::new(None);

fn saved() -> std::sync::MutexGuard<'static, Option<imp::Saved>> {
    SAVED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Restores the terminal mode if the echo is currently off (idempotent).
pub fn restore() {
    if let Some(s) = saved().take() {
        imp::restore(&s);
    }
}

/// Guard: echo off from creation until drop.
pub struct EchoOff {
    active: bool,
}

impl EchoOff {
    pub fn new() -> EchoOff {
        if !std::io::stdin().is_terminal() {
            return EchoOff { active: false };
        }
        let mut slot = saved();
        if slot.is_some() {
            // already off (nested use): the outer guard restores
            return EchoOff { active: false };
        }
        match imp::disable() {
            Some(s) => {
                *slot = Some(s);
                drop(slot);
                watch_interrupt();
                EchoOff { active: true }
            }
            None => EchoOff { active: false },
        }
    }

    /// Whether the echo was really switched off (the typed line break is then not shown either).
    pub fn active(&self) -> bool {
        self.active
    }
}

impl Default for EchoOff {
    fn default() -> Self {
        EchoOff::new()
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        if self.active {
            restore();
        }
    }
}

/// Ctrl-C ends the process without running destructors: restore the terminal first. Started once;
/// it stays for the rest of the command, so Ctrl-C keeps ending the process (exit code 130) after
/// the handler replaced the default action.
fn watch_interrupt() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
    STARTED.call_once(|| {
        handle.spawn(async {
            if tokio::signal::ctrl_c().await.is_ok() {
                restore();
                eprintln!();
                std::process::exit(130);
            }
        });
    });
}

#[cfg(unix)]
mod imp {
    pub struct Saved(libc::termios);

    pub fn disable() -> Option<Saved> {
        let mut t = std::mem::MaybeUninit::<libc::termios>::uninit();
        // SAFETY: `t` is a valid, writable termios; tcgetattr fills it completely when it returns 0.
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, t.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: initialized by the successful tcgetattr above.
        let orig = unsafe { t.assume_init() };
        let mut off = orig;
        off.c_lflag &= !libc::ECHO;
        // SAFETY: `off` is a valid termios obtained from tcgetattr.
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &off) } != 0 {
            return None;
        }
        Some(Saved(orig))
    }

    pub fn restore(s: &Saved) {
        // SAFETY: `s.0` is the termios read from this terminal before the change.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &s.0);
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::os::windows::io::AsRawHandle;

    const ENABLE_ECHO_INPUT: u32 = 0x0004;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleMode(handle: *mut core::ffi::c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: *mut core::ffi::c_void, mode: u32) -> i32;
    }

    /// Previous console mode of stdin.
    pub struct Saved(u32);

    pub fn disable() -> Option<Saved> {
        let h = std::io::stdin().as_raw_handle();
        let mut mode: u32 = 0;
        // SAFETY: `h` is the process's stdin handle, `mode` a valid out pointer.
        if unsafe { GetConsoleMode(h, &mut mode) } == 0 {
            return None;
        }
        // SAFETY: same handle; only the echo bit is cleared.
        if unsafe { SetConsoleMode(h, mode & !ENABLE_ECHO_INPUT) } == 0 {
            return None;
        }
        Some(Saved(mode))
    }

    pub fn restore(s: &Saved) {
        let h = std::io::stdin().as_raw_handle();
        // SAFETY: restores the mode read from this console before the change.
        unsafe {
            SetConsoleMode(h, s.0);
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    pub struct Saved;

    pub fn disable() -> Option<Saved> {
        None
    }

    pub fn restore(_: &Saved) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests run without a terminal on stdin: nothing is changed, nothing is left to restore.
    #[test]
    fn no_terminal_no_change() {
        if std::io::stdin().is_terminal() {
            return;
        }
        let g = EchoOff::new();
        assert!(!g.active());
        drop(g);
        assert!(saved().is_none());
        restore();
    }
}
