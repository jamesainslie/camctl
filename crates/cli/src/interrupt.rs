//! Catching Ctrl-C, `kill` and a closed terminal while a timed move runs,
//! so camctl sends the move's stop before it exits.

use std::io;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use crate::commands::Hold;
use crate::exit::Exit;

/// The signals a timed move catches: Ctrl-C, `kill` and a closed terminal.
const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

/// The last signal caught while an [`Interrupt`] is in place, or 0.
static CAUGHT: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_signal(signal: libc::c_int) {
    CAUGHT.store(signal, Ordering::SeqCst);
}

/// Catches SIGINT, SIGTERM and SIGHUP from [`Interrupt::catch`] until it
/// is dropped, which puts back the handling it replaced. A signal the
/// process ignores (`trap '' INT`, or a background job's SIGINT) stays
/// ignored.
#[derive(Debug)]
pub struct Interrupt {
    /// Each signal this replaced, with what it replaced.
    replaced: Vec<(libc::c_int, libc::sigaction)>,
}

impl Interrupt {
    /// Start catching, forgetting any signal an earlier `Interrupt` caught.
    pub fn catch() -> io::Result<Self> {
        CAUGHT.store(0, Ordering::SeqCst);
        let mut interrupt = Interrupt {
            replaced: Vec::with_capacity(SIGNALS.len()),
        };
        for signal in SIGNALS {
            // SAFETY: sigaction is plain C data, for which all zeroes is a
            // valid value (an empty mask, no flags, SIG_DFL).
            let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
            // SAFETY: a null new action only reads the disposition into
            // `old`, which outlives the call.
            if unsafe { libc::sigaction(signal, std::ptr::null(), &raw mut old) } != 0 {
                return Err(io::Error::last_os_error());
            }
            if old.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            // SAFETY: as above, all zeroes is a valid sigaction.
            let mut new: libc::sigaction = unsafe { std::mem::zeroed() };
            new.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            // Writes to the camera and the terminal carry on after the
            // handler, rather than failing with EINTR.
            new.sa_flags = libc::SA_RESTART;
            // SAFETY: the handler only stores to an atomic, which is
            // async-signal-safe, and has the one-argument signature that
            // sigaction expects without SA_SIGINFO. Both pointers are to
            // live locals.
            if unsafe { libc::sigaction(signal, &raw const new, std::ptr::null_mut()) } != 0 {
                // Dropping `interrupt` puts back the ones already replaced.
                return Err(io::Error::last_os_error());
            }
            interrupt.replaced.push((signal, old));
        }
        Ok(interrupt)
    }
}

impl Hold for Interrupt {
    fn wait(&mut self, duration: Duration) -> bool {
        // Past what an Instant can hold, wait for a signal alone.
        let end = Instant::now().checked_add(duration);
        loop {
            if CAUGHT.load(Ordering::SeqCst) != 0 {
                return false;
            }
            let mut nap = Duration::from_millis(20);
            if let Some(end) = end {
                let now = Instant::now();
                if now >= end {
                    return true;
                }
                nap = nap.min(end - now);
            }
            std::thread::sleep(nap);
        }
    }

    fn caught(&self) -> Option<Exit> {
        match CAUGHT.load(Ordering::SeqCst) {
            libc::SIGINT => Some(Exit::Interrupted),
            libc::SIGTERM => Some(Exit::Terminated),
            libc::SIGHUP => Some(Exit::HungUp),
            _ => None,
        }
    }
}

impl Drop for Interrupt {
    fn drop(&mut self) {
        for (signal, old) in self.replaced.iter().rev() {
            // SAFETY: `old` is the disposition sigaction reported for this
            // signal, so putting it back is sound; the old-action pointer
            // is null.
            unsafe {
                libc::sigaction(*signal, old, std::ptr::null_mut());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, PoisonError};

    use super::*;

    /// These tests change process-wide signal handling, so one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    extern "C" fn marker(_signal: libc::c_int) {}

    fn handler(f: extern "C" fn(libc::c_int)) -> libc::sighandler_t {
        f as libc::sighandler_t
    }

    /// The current disposition of `signal`.
    fn disposition(signal: libc::c_int) -> libc::sighandler_t {
        // SAFETY: an all-zero sigaction is a valid value to be overwritten.
        let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: a null new action only reads the disposition into `old`.
        let rc = unsafe { libc::sigaction(signal, std::ptr::null(), &raw mut old) };
        assert_eq!(rc, 0);
        old.sa_sigaction
    }

    /// Set `signal`'s disposition, returning the one it replaced.
    fn set_disposition(signal: libc::c_int, to: libc::sighandler_t) -> libc::sighandler_t {
        // SAFETY: signal(3) with SIG_DFL, SIG_IGN or a handler that does
        // nothing async-signal-unsafe.
        unsafe { libc::signal(signal, to) }
    }

    fn raise(signal: libc::c_int) {
        // SAFETY: raise(3) delivers to this thread, before it returns, a
        // signal whose disposition the caller has set.
        assert_eq!(unsafe { libc::raise(signal) }, 0);
    }

    #[test]
    fn a_signal_cuts_the_wait_short_and_the_old_handlers_come_back() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let original = SIGNALS.map(|s| set_disposition(s, libc::SIG_DFL));
        // A handler of the caller's own, an ignored signal and the default.
        set_disposition(libc::SIGINT, handler(marker));
        set_disposition(libc::SIGTERM, libc::SIG_IGN);
        {
            let mut interrupt = Interrupt::catch().unwrap();
            assert_eq!(disposition(libc::SIGINT), handler(on_signal));
            assert_eq!(disposition(libc::SIGHUP), handler(on_signal));
            // An ignored signal stays ignored, as for a background job.
            assert_eq!(disposition(libc::SIGTERM), libc::SIG_IGN);
            raise(libc::SIGTERM);
            assert!(interrupt.wait(Duration::from_millis(30)));
            assert_eq!(interrupt.caught(), None);

            raise(libc::SIGINT);
            let start = Instant::now();
            assert!(!interrupt.wait(Duration::from_secs(5)));
            assert!(start.elapsed() < Duration::from_secs(2));
            assert_eq!(interrupt.caught(), Some(Exit::Interrupted));
        }
        assert_eq!(disposition(libc::SIGINT), handler(marker));
        assert_eq!(disposition(libc::SIGTERM), libc::SIG_IGN);
        assert_eq!(disposition(libc::SIGHUP), libc::SIG_DFL);
        for (signal, was) in SIGNALS.into_iter().zip(original) {
            set_disposition(signal, was);
        }
    }

    #[test]
    fn a_signal_from_elsewhere_ends_a_wait_with_no_end() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let original = SIGNALS.map(|s| set_disposition(s, libc::SIG_DFL));
        for (signal, exit) in [
            (libc::SIGTERM, Exit::Terminated),
            (libc::SIGHUP, Exit::HungUp),
        ] {
            let mut interrupt = Interrupt::catch().unwrap();
            assert_eq!(interrupt.caught(), None, "left over from before");
            let sender = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                // SAFETY: kill(2) on this process, for a signal it catches.
                unsafe { libc::kill(libc::getpid(), signal) }
            });
            // Longer than any Instant can reach: no deadline at all.
            assert!(!interrupt.wait(Duration::MAX));
            assert_eq!(sender.join().unwrap(), 0);
            assert_eq!(interrupt.caught(), Some(exit));
        }
        for (signal, was) in SIGNALS.into_iter().zip(original) {
            set_disposition(signal, was);
        }
    }
}
