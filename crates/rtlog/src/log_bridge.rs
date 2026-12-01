//! Bridge from the [`log`] crate (feature `log`): the `log::info!` calls of
//! your dependencies go into the same rtlog stream as your own records.
//!
//! ```
//! rtlog::log_bridge::init().unwrap();
//! log::warn!(target: "net", "retry {} of {}", 2, 5);
//! // decoded as: WARN  net: retry 2 of 5
//! ```
//!
//! **This is not the cost of an rtlog call.** `log` hands a logger an already
//! built `fmt::Arguments`, so the message is formatted on the calling thread,
//! into a buffer on its stack, and travels as a string. There is still no
//! lock, no allocation by rtlog and no I/O on that thread, and the record is
//! dropped and counted when the ring is full. Use the bridge to collect what
//! other crates log; write your own records with [`info!`](crate::info) and
//! the other rtlog macros, which send the arguments as binary.
//!
//! A bridged record keeps its level and its target (normally the module
//! path); file and line are those of the bridge, not of the `log` call. The
//! message is cut at 127 bytes and the target at 100, on a character
//! boundary; the decoder marks a cut string with `…`.

use core::fmt::{self, Write};

use crate::arg::DYN_CAP;
use crate::Level;

/// Longest target kept. With the message it must fit one frame's arguments
/// ([`ARGS_CAP`](crate::ARGS_CAP)): 2 + 100 + 2 + 127 bytes.
const TARGET_CAP: usize = 100;

/// Room for a message one character longer than rtlog keeps, so that a long
/// message is seen as cut by [`Log for str`](crate::Log) and marked as such.
const BUF: usize = DYN_CAP + 4;

/// The message, formatted on the stack; what does not fit is left out.
struct Message {
    bytes: [u8; BUF],
    len: usize,
}

impl Write for Message {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let mut n = s.len().min(BUF - self.len);
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        // Never an error: a `Display` impl that sees one may stop early or
        // panic, and a cut message is the documented outcome.
        Ok(())
    }
}

impl Message {
    fn as_str(&self) -> &str {
        // Only whole characters of `&str`s were copied in.
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

/// `s` cut to at most `cap` bytes on a character boundary.
fn cut(s: &str, cap: usize) -> &str {
    let mut end = s.len().min(cap);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn level(level: log::Level) -> Level {
    match level {
        log::Level::Error => Level::Error,
        log::Level::Warn => Level::Warn,
        log::Level::Info => Level::Info,
        log::Level::Debug => Level::Debug,
        log::Level::Trace => Level::Trace,
    }
}

/// A [`log::Log`] that writes each record to the calling thread's rtlog ring.
///
/// [`init`] installs it. Use the type directly to combine it with another
/// logger. The level filter is rtlog's ([`set_level`](crate::set_level)).
#[derive(Clone, Copy, Debug, Default)]
pub struct Bridge;

impl log::Log for Bridge {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        crate::enabled(level(metadata.level()))
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let mut message = Message {
            bytes: [0; BUF],
            len: 0,
        };
        let _ = message.write_fmt(*record.args());
        let (target, text) = (cut(record.target(), TARGET_CAP), message.as_str());
        // One site per level: the level is part of a site's descriptor.
        match record.level() {
            log::Level::Error => crate::error!("{}: {}", target, text),
            log::Level::Warn => crate::warn!("{}: {}", target, text),
            log::Level::Info => crate::info!("{}: {}", target, text),
            log::Level::Debug => crate::debug!("{}: {}", target, text),
            log::Level::Trace => crate::trace!("{}: {}", target, text),
        }
    }

    /// Nothing to do: the drain moves the frames out.
    fn flush(&self) {}
}

/// Make rtlog the process's `log` logger. Fails if one is already set.
///
/// `log`'s own maximum level is set to `Trace`, so that rtlog's level
/// ([`set_level`](crate::set_level), which can change while the program
/// runs) is the only filter.
pub fn init() -> Result<(), log::SetLoggerError> {
    static BRIDGE: Bridge = Bridge;
    log::set_logger(&BRIDGE)?;
    log::set_max_level(log::LevelFilter::Trace);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_cut_on_a_character_boundary_and_never_fails() {
        let mut m = Message {
            bytes: [0; BUF],
            len: 0,
        };
        write!(m, "{}", "é".repeat(BUF)).unwrap();
        assert_eq!(m.len, BUF - 1); // 65 two-byte characters; the 66th does not fit
        write!(m, "more").unwrap();
        assert_eq!(m.as_str().len(), BUF);
        assert!(m.as_str().ends_with("ém"));
    }

    #[test]
    fn targets_are_cut_on_a_character_boundary() {
        assert_eq!(cut("net", TARGET_CAP), "net");
        assert_eq!(cut("aé", 2), "a");
        assert_eq!(cut(&"x".repeat(300), TARGET_CAP).len(), TARGET_CAP);
    }

    #[test]
    fn levels_map_one_to_one() {
        for (theirs, ours) in [
            (log::Level::Error, Level::Error),
            (log::Level::Warn, Level::Warn),
            (log::Level::Info, Level::Info),
            (log::Level::Debug, Level::Debug),
            (log::Level::Trace, Level::Trace),
        ] {
            assert_eq!(level(theirs), ours);
        }
    }
}
