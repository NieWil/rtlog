//! Live decoding of a stream that is still arriving (`rtlog decode --follow`):
//! a growing capture file, a pipe, a serial port read through `cat`.
//!
//! [`Follower`] takes the bytes as they come and returns each event as soon as
//! its frame is whole. [`follow`] reads from any [`Read`] and writes one text
//! or JSON line per event, in arrival order: unlike [`decode_with`](crate::decode_with)
//! it cannot sort the contexts by timestamp, because the end of the stream is
//! not known.
//!
//! ```
//! use rtlog_decode::{follow, Contract, Options};
//!
//! rtlog::info!("valve open={}", true);
//! let mut drain = rtlog::Drain::new(Vec::new());
//! drain.poll().unwrap();
//!
//! let contract = Contract::from_jsonl(&rtlog::contract::to_jsonl()).unwrap();
//! let mut text = Vec::new();
//! // `|| false`: stop at the end of the input instead of waiting for more.
//! let stats = follow::follow(&contract, &drain.transport()[..], &mut text, &Options::default(), || false)
//!     .unwrap();
//! assert!(stats.records >= 1);
//! assert!(String::from_utf8(text).unwrap().contains("INFO  valve open=true"));
//! ```

use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Write};

use rtlog::wire::{self, HEADER_LEN};

use crate::stream::{DecodeError, Event, Partial, Session};
use crate::{Contract, Decoded, Item, JsonRenderer, Options, Output, TextRenderer};

/// No frame is longer: a log record is at most [`rtlog::FRAME_MAX`] (259)
/// bytes and a context name frame 265. A frame that is not whole within this
/// many bytes is invalid, not late.
pub const FRAME_LIMIT: usize = 512;

/// Parsed bytes are released once this many have accumulated.
const COMPACT_AT: usize = 4096;

/// One step of a followed stream.
#[derive(Clone, Debug, PartialEq)]
pub enum Step<'c> {
    /// A decoded frame.
    Event(Event<'c>),
    /// A stretch that could not be decoded; decoding went on at a resync frame.
    Gap {
        /// Byte offset in the stream where the bad stretch starts.
        offset: usize,
        /// What was wrong with the first bad frame.
        reason: String,
        /// Bytes skipped up to the resync frame.
        skipped: usize,
    },
}

/// A bad frame was met; bytes are skipped until a resync frame.
struct Lost {
    error: DecodeError,
    skipped: usize,
}

/// Incremental decoder: bytes in with [`feed`](Self::feed), events out with
/// [`next`](Self::next) as soon as they are complete.
pub struct Follower<'c> {
    contract: &'c Contract,
    force: bool,
    session: Option<Session<'c>>,
    buf: Vec<u8>,
    /// Next unparsed byte of `buf`.
    pos: usize,
    /// Stream offset of `buf[0]`.
    base: usize,
    lost: Option<Lost>,
    /// Bytes skipped so far in gaps that ended at a resync frame.
    pub skipped_bytes: usize,
}

impl<'c> Follower<'c> {
    /// Decode with `contract`. With `force`, a stream whose header names
    /// another contract hash is decoded anyway.
    pub fn new(contract: &'c Contract, force: bool) -> Self {
        Follower {
            contract,
            force,
            session: None,
            buf: Vec::new(),
            pos: 0,
            base: 0,
            lost: None,
            skipped_bytes: 0,
        }
    }

    /// Add bytes that arrived.
    pub fn feed(&mut self, bytes: &[u8]) {
        if self.pos >= COMPACT_AT {
            self.buf.drain(..self.pos);
            self.base += self.pos;
            self.pos = 0;
        }
        self.buf.extend_from_slice(bytes);
    }

    /// Whether the header matched another contract and decoding was forced;
    /// `None` until the header has arrived.
    pub fn mismatched(&self) -> Option<bool> {
        self.session.as_ref().map(|s| s.mismatched)
    }

    /// The next step, or `None` when more bytes are needed. `Err` is a header
    /// or contract error: the stream cannot be decoded at all.
    ///
    /// A bad frame is not an error: the bytes up to the next resync frame are
    /// skipped and reported as one [`Step::Gap`] when that frame arrives.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<Step<'c>>, DecodeError> {
        if self.session.is_none() {
            if self.buf.len() < HEADER_LEN {
                return Ok(None);
            }
            self.session = Some(Session::new(self.contract, &self.buf, self.force)?);
            self.pos = HEADER_LEN;
        }
        if let Some(lost) = self.lost.as_mut() {
            let marker = wire::RESYNC_MARKER;
            let rest = &self.buf[self.pos..];
            let Some(at) = rest.windows(marker.len()).position(|w| w == marker) else {
                // Keep the last bytes: the marker may straddle two reads.
                let keep = rest.len().min(marker.len() - 1);
                lost.skipped += rest.len() - keep;
                self.pos = self.buf.len() - keep;
                return Ok(None);
            };
            self.pos += at;
            let skipped = lost.skipped + at;
            self.skipped_bytes += skipped;
            let (offset, reason) = match self.lost.take().map(|l| l.error) {
                Some(DecodeError::BadFrame { offset, reason }) => (offset, reason),
                Some(DecodeError::UnknownSite { offset, id }) => {
                    (offset, format!("unknown site {id:#010x}"))
                }
                // A frame error is one of the two above.
                other => (0, other.map(|e| e.to_string()).unwrap_or_default()),
            };
            return Ok(Some(Step::Gap {
                offset,
                reason,
                skipped,
            }));
        }
        if self.pos >= self.buf.len() {
            return Ok(None);
        }
        let Some(session) = self.session.as_mut() else {
            return Ok(None);
        };
        let error = match session.next_live(&self.buf, self.pos, self.base) {
            Ok((event, pos)) => {
                self.pos = pos;
                return Ok(Some(Step::Event(event)));
            }
            Err(Partial::NeedMore) if self.buf.len() - self.pos < FRAME_LIMIT => return Ok(None),
            Err(Partial::NeedMore) => DecodeError::BadFrame {
                offset: self.base + self.pos,
                reason: format!("frame not complete within {FRAME_LIMIT} bytes"),
            },
            Err(Partial::Bad(e)) => e,
        };
        // Like the whole-capture decoder: look for a resync frame past the
        // first byte of the bad frame.
        self.lost = Some(Lost { error, skipped: 1 });
        self.pos += 1;
        self.next()
    }

    /// The input ended: what was left undecoded, if anything. An incomplete
    /// last frame, a bad frame with no resync frame after it, or a stream
    /// shorter than its header.
    pub fn finish(mut self) -> Option<DecodeError> {
        if let Some(lost) = self.lost.take() {
            return Some(lost.error);
        }
        let Some(session) = self.session.as_mut() else {
            return Some(DecodeError::BadHeader);
        };
        if self.pos >= self.buf.len() {
            return None;
        }
        session.next_in(&self.buf, self.pos, self.base).err()
    }
}

/// Why [`follow`] stopped without a result.
#[derive(Debug)]
pub enum FollowError {
    /// The header is not rtlog's, or names another wire version or contract.
    Decode(DecodeError),
    /// Reading the input failed.
    Io(std::io::Error),
}

impl fmt::Display for FollowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FollowError::Decode(e) => e.fmt(f),
            FollowError::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for FollowError {}

/// Text lines or JSON lines.
enum Renderer<'c> {
    Text(Box<TextRenderer>),
    Json(JsonRenderer<'c>),
}

/// Turns steps into output lines and counts them.
struct Lines<'c> {
    renderer: Renderer<'c>,
    names: HashMap<u32, String>,
    last_ts: HashMap<u32, u64>,
    now_ns: u64,
    stats: Decoded,
}

impl<'c> Lines<'c> {
    fn line(&mut self, step: Step<'c>) -> Option<String> {
        let item = match step {
            Step::Event(Event::Record(r)) => {
                self.stats.records += 1;
                self.seen(r.ctx, r.ts_ns);
                Item::Record(r)
            }
            Step::Event(Event::SpanOpen {
                ts_ns,
                ctx,
                id,
                parent,
                site,
            }) => {
                self.stats.spans += 1;
                self.seen(ctx, ts_ns);
                Item::SpanOpen {
                    ts_ns,
                    ctx,
                    id,
                    parent,
                    name: &site.fmt,
                }
            }
            Step::Event(Event::SpanClose { ts_ns, ctx, id }) => {
                self.seen(ctx, ts_ns);
                Item::SpanClose { ts_ns, ctx, id }
            }
            Step::Event(Event::Dropped { ctx, count }) => {
                self.stats.dropped += u64::from(count);
                let ts_ns = self.last_ts.get(&ctx).copied().unwrap_or(0);
                Item::Dropped { ts_ns, ctx, count }
            }
            Step::Event(Event::CtxRegister { ctx, name }) => {
                if let Renderer::Text(r) = &mut self.renderer {
                    r.names.insert(ctx, name.clone());
                }
                self.names.insert(ctx, name);
                self.stats.contexts = self.names.len();
                return None;
            }
            Step::Event(Event::Crash { ts_ns, ctx, crash }) => {
                self.stats.crash = Some(crash.clone());
                self.seen(ctx, ts_ns);
                Item::Crash { ts_ns, ctx, crash }
            }
            Step::Event(Event::CtxClose { .. } | Event::CtxTime { .. } | Event::Resync) => {
                return None
            }
            Step::Gap {
                offset,
                reason,
                skipped,
            } => {
                self.stats.gaps += 1;
                Item::Gap {
                    ts_ns: self.now_ns,
                    offset,
                    reason,
                    skipped,
                }
            }
        };
        match &mut self.renderer {
            Renderer::Text(r) => r.render(&item),
            Renderer::Json(r) => r.render(&item, &self.names),
        }
    }

    fn seen(&mut self, ctx: u32, ts_ns: u64) {
        self.last_ts.insert(ctx, ts_ns);
        self.now_ns = self.now_ns.max(ts_ns);
    }
}

/// Decode `input` as it arrives and write one line per event to `out`,
/// flushed after every read, until the input ends.
///
/// When a read returns no byte, `at_end` decides: `true` reads again (the
/// caller waits first, to follow a file that grows), `false` stops. Lines are
/// in arrival order. With `opts.output` [`Output::Json`] they are the JSON
/// lines of [`decode_with`](crate::decode_with) (a span is one line, written
/// when it closes); with any other value they are text, with `opts.color`,
/// `opts.spans` and `opts.fields`.
///
/// The counters are in the result, whose `text` is empty; `error` is set when
/// the input ended inside a frame or after a bad frame with no resync frame.
/// A write error on `out` (a closed pipe) ends the function without error.
pub fn follow<R: Read, W: Write>(
    contract: &Contract,
    mut input: R,
    mut out: W,
    opts: &Options,
    mut at_end: impl FnMut() -> bool,
) -> Result<Decoded, FollowError> {
    let mut follower = Follower::new(contract, opts.force);
    let mut lines: Option<Lines> = None;
    let mut chunk = [0u8; 8192];
    loop {
        let n = match input.read(&mut chunk) {
            Ok(0) if at_end() => continue,
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(FollowError::Io(e)),
        };
        follower.feed(&chunk[..n]);
        while let Some(step) = follower.next().map_err(FollowError::Decode)? {
            let lines = lines.get_or_insert_with(|| {
                let mismatched = follower.mismatched().unwrap_or(false);
                let renderer = if opts.output == Output::Json {
                    Renderer::Json(JsonRenderer::default())
                } else {
                    let mut text = TextRenderer::new(opts.color, opts.spans, mismatched, None);
                    text.fields = opts.fields;
                    Renderer::Text(Box::new(text))
                };
                Lines {
                    renderer,
                    names: HashMap::new(),
                    last_ts: HashMap::new(),
                    now_ns: 0,
                    stats: Decoded::default(),
                }
            });
            if let Some(line) = lines.line(step) {
                if writeln!(out, "{line}").is_err() {
                    return Ok(finish(lines.stats.clone(), follower));
                }
            }
        }
        if out.flush().is_err() {
            break;
        }
    }
    let stats = lines.map(|l| l.stats).unwrap_or_default();
    Ok(finish(stats, follower))
}

fn finish(mut stats: Decoded, follower: Follower<'_>) -> Decoded {
    stats.skipped_bytes = follower.skipped_bytes;
    stats.error = follower.finish();
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Kind;

    fn contract() -> Contract {
        Contract::from_jsonl(
            r#"{"id":1,"kind":"log","level":"info","module":"m","file":"f.rs","line":1,"column":1,"fmt":"n={}","nargs":1}
{"id":2,"kind":"span","level":"info","module":"m","file":"f.rs","line":2,"column":1,"fmt":"work","nargs":0}"#,
        )
        .unwrap()
    }

    fn header(c: &Contract) -> Vec<u8> {
        rtlog::wire::Header::new(c.hash(), 1_000_000_000)
            .encode()
            .to_vec()
    }

    /// A record of site 1 on context `ctx`, `delta` ticks after the last one.
    fn record(ctx: u8, delta: u8, n: u8) -> Vec<u8> {
        let mut f = 1u32.to_le_bytes().to_vec();
        f.extend_from_slice(&[delta, ctx, rtlog::Tag::U8 as u8, n]);
        f
    }

    fn resync(c: &Contract) -> Vec<u8> {
        let mut f = wire::CTRL_RESYNC.to_le_bytes().to_vec();
        f.extend_from_slice(&header(c));
        f
    }

    fn drain<'c>(f: &mut Follower<'c>) -> Vec<Step<'c>> {
        let mut steps = Vec::new();
        while let Some(step) = f.next().unwrap() {
            steps.push(step);
        }
        steps
    }

    fn times(steps: &[Step<'_>]) -> Vec<u64> {
        steps
            .iter()
            .filter_map(|s| match s {
                Step::Event(Event::Record(r)) => Some(r.ts_ns),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_test_contract_has_a_log_site_and_a_span_site() {
        let c = contract();
        assert_eq!(c.site(1).unwrap().kind, Kind::Log);
        assert_eq!(c.site(2).unwrap().kind, Kind::Span);
    }

    #[test]
    fn a_stream_fed_byte_by_byte_decodes_like_the_whole_capture() {
        let c = contract();
        let mut stream = header(&c);
        for n in 0..40u8 {
            stream.extend(record(n % 3, 5, n));
        }
        let whole: Vec<u64> = crate::Decoder::new(&c, &stream, false)
            .unwrap()
            .map(|e| match e.unwrap() {
                Event::Record(r) => r.ts_ns,
                other => panic!("{other:?}"),
            })
            .collect();
        let mut f = Follower::new(&c, false);
        let mut live = Vec::new();
        for byte in &stream {
            f.feed(std::slice::from_ref(byte));
            live.extend(times(&drain(&mut f)));
        }
        // The clocks advance once per frame, however often a cut frame was retried.
        assert_eq!(live, whole);
        assert_eq!(live.len(), 40);
        assert_eq!(f.mismatched(), Some(false));
        assert_eq!(f.finish(), None);
    }

    #[test]
    fn nothing_is_decoded_before_the_header_is_whole() {
        let c = contract();
        let h = header(&c);
        let mut f = Follower::new(&c, false);
        f.feed(&h[..HEADER_LEN - 1]);
        assert_eq!(f.next().unwrap(), None);
        assert_eq!(f.mismatched(), None);
        assert_eq!(f.finish(), Some(DecodeError::BadHeader));
    }

    #[test]
    fn a_header_error_is_returned() {
        let c = contract();
        let mut f = Follower::new(&c, false);
        f.feed(&[0u8; HEADER_LEN]);
        assert_eq!(f.next(), Err(DecodeError::BadHeader));
    }

    #[test]
    fn a_bad_frame_becomes_a_gap_when_the_resync_frame_arrives() {
        let c = contract();
        let mut f = Follower::new(&c, false);
        f.feed(&header(&c));
        f.feed(&record(1, 5, 1));
        // An unknown site, then bytes that carry no resync marker yet.
        f.feed(&[0x99, 0, 0, 0, 1, 2, 3]);
        let steps = drain(&mut f);
        assert_eq!(times(&steps), [5]);
        assert_eq!(f.next().unwrap(), None);
        // The marker arrives split over two reads.
        let r = resync(&c);
        f.feed(&r[..3]);
        assert_eq!(f.next().unwrap(), None);
        f.feed(&r[3..]);
        f.feed(&record(1, 5, 2));
        let steps = drain(&mut f);
        assert_eq!(
            steps[0],
            Step::Gap {
                offset: HEADER_LEN + 8,
                reason: "unknown site 0x00000099".to_owned(),
                skipped: 7,
            }
        );
        assert_eq!(steps[1], Step::Event(Event::Resync));
        assert_eq!(times(&steps), [10]);
        assert_eq!(f.skipped_bytes, 7);
        assert_eq!(f.finish(), None);
    }

    #[test]
    fn the_end_of_input_reports_what_was_left() {
        let c = contract();
        // Inside a frame.
        let mut f = Follower::new(&c, false);
        f.feed(&header(&c));
        f.feed(&record(1, 5, 1)[..6]);
        assert_eq!(f.next().unwrap(), None);
        assert!(matches!(
            f.finish(),
            Some(DecodeError::BadFrame { offset, .. }) if offset == HEADER_LEN
        ));
        // After a bad frame with no resync frame.
        let mut f = Follower::new(&c, false);
        f.feed(&header(&c));
        f.feed(&[0x99, 0, 0, 0, 0, 0]);
        assert_eq!(f.next().unwrap(), None);
        assert_eq!(
            f.finish(),
            Some(DecodeError::UnknownSite {
                offset: HEADER_LEN,
                id: 0x99
            })
        );
    }

    #[test]
    fn a_frame_that_never_completes_is_bad_not_late() {
        let c = contract();
        let mut f = Follower::new(&c, false);
        f.feed(&header(&c));
        // A string argument announcing more bytes than any frame holds would
        // otherwise stall the stream: site 1, then varints that never end.
        f.feed(&1u32.to_le_bytes());
        f.feed(&[0x80; 4]);
        assert_eq!(f.next().unwrap(), None);
        f.feed(&[0x80; 4]);
        assert_eq!(f.next().unwrap(), None);
        f.feed(&vec![0x80; FRAME_LIMIT]);
        assert_eq!(f.next().unwrap(), None);
        f.feed(&resync(&c));
        let steps = drain(&mut f);
        assert!(
            matches!(&steps[0], Step::Gap { offset, skipped, .. }
                if *offset == HEADER_LEN && *skipped == 4 + 8 + FRAME_LIMIT),
            "{steps:?}"
        );
    }

    #[test]
    fn parsed_bytes_are_released_and_offsets_stay_those_of_the_stream() {
        let c = contract();
        let mut f = Follower::new(&c, false);
        f.feed(&header(&c));
        let mut fed = HEADER_LEN;
        for n in 0..2000u32 {
            f.feed(&record(1, 1, n as u8));
            fed += 8;
            assert_eq!(drain(&mut f).len(), 1);
        }
        assert!(f.buf.len() <= COMPACT_AT + 8, "{}", f.buf.len());
        f.feed(&[0x99, 0, 0, 0]);
        f.feed(&resync(&c));
        assert!(matches!(&drain(&mut f)[0], Step::Gap { offset, .. } if *offset == fed));
    }

    /// A reader that hands out its chunks one per call, then an error or the end.
    struct Chunks(Vec<std::io::Result<Vec<u8>>>);

    impl Read for Chunks {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            let chunk = self.0.remove(0)?;
            out[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    fn span(open: bool, id: u8) -> Vec<u8> {
        let ctrl = if open {
            wire::CTRL_SPAN_OPEN
        } else {
            wire::CTRL_SPAN_CLOSE
        };
        let mut f = ctrl.to_le_bytes().to_vec();
        f.extend_from_slice(&[10, 1]);
        if open {
            f.extend_from_slice(&2u32.to_le_bytes());
        }
        f.extend_from_slice(&u64::from(id).to_le_bytes());
        if open {
            f.extend_from_slice(&0u64.to_le_bytes());
        }
        f
    }

    fn whole_stream(c: &Contract) -> Vec<u8> {
        let mut s = header(c);
        // ctx_register 1 "main"
        s.extend_from_slice(&wire::CTRL_CTX_REGISTER.to_le_bytes());
        s.extend_from_slice(&[1, 4]);
        s.extend_from_slice(b"main");
        s.extend(span(true, 7));
        s.extend(record(1, 5, 42));
        s.extend(span(false, 7));
        // dropped: ctx 1, 3 frames
        s.extend_from_slice(&wire::CTRL_DROPPED.to_le_bytes());
        s.push(1);
        s.extend_from_slice(&3u32.to_le_bytes());
        // ctx_close 1
        s.extend_from_slice(&wire::CTRL_CTX_CLOSE.to_le_bytes());
        s.push(1);
        s
    }

    #[test]
    fn follow_writes_lines_in_arrival_order_and_counts() {
        let c = contract();
        let stream = whole_stream(&c);
        let (a, b) = stream.split_at(HEADER_LEN + 20);
        let mut ends = 0;
        let mut out = Vec::new();
        let stats = follow(
            &c,
            Chunks(vec![
                Ok(a.to_vec()),
                Err(std::io::ErrorKind::Interrupted.into()),
                Ok(vec![]),
                Ok(b.to_vec()),
            ]),
            &mut out,
            &Options::default(),
            || {
                ends += 1;
                ends == 1
            },
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].ends_with("▶ work"), "{text}");
        assert!(
            lines[1].contains("main") && lines[1].ends_with("n=42"),
            "{text}"
        );
        assert!(lines[2].contains("◀ work"), "{text}");
        assert!(lines[3].contains("3 frames dropped"), "{text}");
        assert_eq!(
            (stats.records, stats.spans, stats.contexts, stats.dropped),
            (1, 1, 1, 3)
        );
        assert_eq!(stats.error, None);
        assert_eq!(ends, 2);
    }

    #[test]
    fn follow_writes_json_lines_like_the_whole_capture_decoder() {
        let c = contract();
        let mut stream = whole_stream(&c);
        stream.extend_from_slice(&[0x99, 0, 0, 0]);
        stream.extend(resync(&c));
        stream.extend_from_slice(&wire::CTRL_CRASH.to_le_bytes());
        stream.extend_from_slice(&[1, 1, 1]);
        stream.extend_from_slice(&[0; 4 + 4 + 8 + 8 + 1]);
        let opts = Options {
            output: Output::Json,
            ..Options::default()
        };
        let mut out = Vec::new();
        let stats = follow(&c, &stream[..], &mut out, &opts, || false).unwrap();
        assert_eq!(stats.error, None);
        let live = String::from_utf8(out).unwrap();
        // One context, so arrival order is timestamp order: the same lines.
        let whole = crate::decode_with(&c, &stream, &opts).unwrap();
        let sorted = |text: &str| {
            let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
            lines.sort();
            lines
        };
        assert_eq!(sorted(&live), sorted(&whole.text));
        let types: Vec<String> = live
            .lines()
            .map(|l| {
                serde_json::from_str::<serde_json::Value>(l).unwrap()["type"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(types, ["log", "span", "dropped", "gap", "crash"]);
        assert!(live.contains(r#""ctx_name":"main""#), "{live}");
    }

    #[test]
    fn follow_reports_gaps_crashes_and_a_cut_end() {
        let c = contract();
        let mut stream = header(&c);
        stream.extend_from_slice(&[0x99, 0, 0, 0]);
        stream.extend(resync(&c));
        // crash: delta 1, ctx 1, kind 1 (signal), SIGSEGV, code, addr, pc, no message
        stream.extend_from_slice(&wire::CTRL_CRASH.to_le_bytes());
        stream.extend_from_slice(&[1, 1, 1]);
        stream.extend_from_slice(&11u32.to_le_bytes());
        stream.extend_from_slice(&[0; 4 + 8 + 8 + 1]);
        stream.extend_from_slice(&record(1, 1, 1)[..5]);
        let mut out = Vec::new();
        let opts = Options {
            spans: false,
            ..Options::default()
        };
        let stats = follow(&c, &stream[..], &mut out, &opts, || false).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("GAP") && text.contains("CRASH"), "{text}");
        assert_eq!((stats.gaps, stats.skipped_bytes), (1, 4));
        assert!(stats.crash.is_some());
        assert!(matches!(stats.error, Some(DecodeError::BadFrame { .. })));
    }

    #[test]
    fn follow_fails_on_a_bad_header_or_a_read_error() {
        let c = contract();
        let e = follow(&c, &[0u8; 32][..], Vec::new(), &Options::default(), || {
            false
        })
        .unwrap_err();
        assert!(matches!(e, FollowError::Decode(DecodeError::BadHeader)));
        assert!(e.to_string().contains("not an rtlog stream"));
        let broken = Chunks(vec![Err(std::io::Error::other("unplugged"))]);
        let e = follow(&c, broken, Vec::new(), &Options::default(), || false).unwrap_err();
        assert!(matches!(e, FollowError::Io(_)));
        assert_eq!(e.to_string(), "unplugged");
        // An empty input is a stream without a header.
        let stats = follow(&c, &[][..], Vec::new(), &Options::default(), || false).unwrap();
        assert_eq!(stats.error, Some(DecodeError::BadHeader));
    }

    /// A writer that refuses writes, or only the flush.
    struct Closed {
        write_fails: bool,
    }

    impl Write for Closed {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if self.write_fails {
                Err(std::io::ErrorKind::BrokenPipe.into())
            } else {
                Ok(b.len())
            }
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }

    #[test]
    fn a_closed_output_ends_following_without_error() {
        let c = contract();
        let stream = whole_stream(&c);
        for write_fails in [true, false] {
            let stats = follow(
                &c,
                &stream[..],
                Closed { write_fails },
                &Options::default(),
                || panic!("the input is not read again"),
            )
            .unwrap();
            assert_eq!(stats.spans, 1);
        }
    }
}
