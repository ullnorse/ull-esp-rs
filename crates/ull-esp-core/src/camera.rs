//! The hardware-free half of a JPEG camera capture: finding frames in the
//! sensor's byte stream ([`Framer`]) and sharing a few frame buffers between
//! the capture and its readers ([`Slots`]). `ull-esp-platform::camera` drives
//! both from its DMA interrupt.
//!
//! A frame starts at the JPEG SOI marker (`FF D8`) and ends at EOI
//! (`FF D9`). Inside a frame the encoder stuffs every `FF` of entropy data
//! with `00` (ITU T.81 §B.1.1.5), so neither marker can occur in the middle
//! of one; an SOI inside a frame means its EOI was lost.

/// Second byte of the JPEG start-of-image marker `FF D8` (ITU T.81 Table B.1).
const SOI: u8 = 0xD8;
/// Second byte of the JPEG end-of-image marker `FF D9` (ITU T.81 Table B.1).
const EOI: u8 = 0xD9;

/// Copies the bytes from SOI to EOI into a frame buffer.
#[derive(Debug, Default, Clone)]
pub struct Framer {
    /// Bytes of the current frame written so far; `None` between frames.
    len: Option<usize>,
    prev: u8,
    /// An SOI was copied since the last [`Self::take_started`].
    started: bool,
    /// Frames dropped because they outgrew the buffer.
    pub overflows: u32,
    /// Frames dropped because a new SOI came before their EOI.
    pub truncated: u32,
}

impl Framer {
    /// A framer between frames, with zeroed counters.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            len: None,
            prev: 0,
            started: false,
            overflows: 0,
            truncated: 0,
        }
    }

    /// Forgets a frame in progress, as after a gap in the stream.
    pub fn reset(&mut self) {
        (self.len, self.prev, self.started) = (None, 0, false);
    }

    /// Whether a frame started since the last call. Asked after every
    /// [`Self::feed`], it belongs to the frame that call returned, or else to
    /// the one still in progress: `feed` returns at each EOI, before it can
    /// see the next SOI.
    pub fn take_started(&mut self) -> bool {
        core::mem::take(&mut self.started)
    }

    /// Takes bytes from `bytes` and copies a frame into `out`. Returns the
    /// frame's length as soon as its EOI is copied, leaving the rest of
    /// `bytes` for the next call; returns `None` when `bytes` runs out first.
    /// The caller hands the same `out` back until a frame is returned.
    pub fn feed(&mut self, bytes: &mut impl Iterator<Item = u8>, out: &mut [u8]) -> Option<usize> {
        let mut prev = self.prev;
        let done = 'feed: loop {
            let Some(mut n) = self.len else {
                // Between frames: only an SOI matters.
                loop {
                    let Some(byte) = bytes.next() else {
                        break 'feed None;
                    };
                    let marker = prev == 0xFF;
                    prev = byte;
                    if marker && byte == SOI {
                        self.started = true;
                        self.len = start(out);
                        continue 'feed;
                    }
                }
            };
            // Inside a frame, the hot loop: copy until EOI, SOI or a full buffer.
            loop {
                let Some(byte) = bytes.next() else {
                    self.len = Some(n);
                    break 'feed None;
                };
                let marker = prev == 0xFF;
                prev = byte;
                if marker && byte == SOI {
                    self.truncated += 1;
                    self.started = true;
                    self.len = start(out);
                    continue 'feed;
                }
                let Some(slot) = out.get_mut(n) else {
                    self.overflows += 1;
                    self.len = None;
                    continue 'feed;
                };
                *slot = byte;
                n += 1;
                if marker && byte == EOI {
                    self.len = None;
                    break 'feed Some(n);
                }
            }
        };
        self.prev = prev;
        done
    }
}

/// Writes an SOI at the start of `out` and returns its length, or `None` if
/// it does not fit.
fn start(out: &mut [u8]) -> Option<usize> {
    out.get_mut(..2).map(|start| {
        start.copy_from_slice(&[0xFF, SOI]);
        2
    })
}

/// A finished frame: which buffer holds it, its length, its sequence number
/// (1 for the first frame, then counting up and wrapping) and when it
/// started.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Finished {
    /// Buffer index.
    pub slot: usize,
    /// Frame length in bytes.
    pub len: usize,
    /// Frames finished before it, plus one.
    pub sequence: u32,
    /// The `started` given to [`Slots::finish`].
    pub started: u64,
}

/// Who owns each of `N` frame buffers: the capture fills one, the newest
/// finished frame stays in another until a newer one replaces it, and any
/// number of readers share it.
///
/// Invariant: the buffer being filled is never the newest one and no reader
/// holds it, so the capture never writes under a reader. With at least
/// `readers + 2` buffers the capture always has a free one; with fewer it
/// refills its buffer instead of publishing, until a reader lets go.
#[derive(Debug, Clone)]
pub struct Slots<const N: usize> {
    filling: usize,
    latest: Option<Finished>,
    /// Whether any reader took [`Self::latest`].
    taken: bool,
    readers: [u8; N],
    sequence: u32,
    /// Finished frames nobody took before a newer one replaced them.
    pub replaced: u32,
    /// Finished frames thrown away because every other buffer was held.
    pub dropped: u32,
}

impl<const N: usize> Default for Slots<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Slots<N> {
    /// Buffer 0 is being filled; nothing is finished.
    #[must_use]
    pub const fn new() -> Self {
        const { assert!(N >= 2, "a capture needs two buffers at least") };
        Self {
            filling: 0,
            latest: None,
            taken: false,
            readers: [0; N],
            sequence: 0,
            replaced: 0,
            dropped: 0,
        }
    }

    /// The buffer the capture writes.
    #[must_use]
    pub const fn filling(&self) -> usize {
        self.filling
    }

    /// The newest finished frame.
    #[must_use]
    pub const fn latest(&self) -> Option<Finished> {
        self.latest
    }

    /// The capture finished `len` bytes in [`Self::filling`], of a frame that
    /// began at `started` on the caller's clock: publishes them as the newest
    /// frame and returns the buffer to fill next.
    pub fn finish(&mut self, len: usize, started: u64) -> usize {
        let done = self.filling;
        let Some(next) = (0..N).find(|&s| s != done && self.readers[s] == 0) else {
            self.dropped += 1;
            return done;
        };
        if self.latest.is_some() && !self.taken {
            self.replaced += 1;
        }
        self.sequence = self.sequence.wrapping_add(1);
        self.latest = Some(Finished {
            slot: done,
            len,
            sequence: self.sequence,
            started,
        });
        self.taken = false;
        self.filling = next;
        next
    }

    /// A reader takes the newest frame unless it is the one numbered `seen`,
    /// the last one this reader took. Hand it back with [`Self::release`].
    pub fn take(&mut self, seen: Option<u32>) -> Option<Finished> {
        let latest = self.latest.filter(|f| Some(f.sequence) != seen)?;
        self.readers[latest.slot] += 1;
        self.taken = true;
        Some(latest)
    }

    /// A reader is done with `slot`.
    pub fn release(&mut self, slot: usize) {
        self.readers[slot] -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_all(framer: &mut Framer, stream: &[u8], out: &mut [u8]) -> Vec<Vec<u8>> {
        let mut bytes = stream.iter().copied();
        let mut frames = Vec::new();
        while let Some(len) = framer.feed(&mut bytes, out) {
            frames.push(out[..len].to_vec());
        }
        frames
    }

    #[test]
    fn frames_are_soi_to_eoi_and_skip_what_lies_between() {
        let mut framer = Framer::new();
        let mut out = [0; 16];
        let stream = [
            0, 0xFF, 0xFF, 0xD8, 1, 0xFF, 0, 0xFF, 0xD9, 7, 7, 0xFF, 0xD8, 2, 0xFF, 0xD9, 9,
        ];
        let frames = feed_all(&mut framer, &stream, &mut out);
        assert_eq!(
            frames,
            [
                vec![0xFF, 0xD8, 1, 0xFF, 0, 0xFF, 0xD9],
                vec![0xFF, 0xD8, 2, 0xFF, 0xD9]
            ]
        );
        assert_eq!((framer.overflows, framer.truncated), (0, 0));
    }

    #[test]
    fn markers_split_across_calls_are_found() {
        let mut framer = Framer::new();
        let mut out = [0; 16];
        let stream = [0xFF, 0xD8, 5, 0xFF, 0xD9];
        let mut frames = Vec::new();
        for byte in stream {
            if let Some(len) = framer.feed(&mut core::iter::once(byte), &mut out) {
                frames.push(out[..len].to_vec());
            }
        }
        assert_eq!(frames, [stream.to_vec()]);
    }

    #[test]
    fn a_frame_without_eoi_is_dropped_at_the_next_soi() {
        let mut framer = Framer::new();
        let mut out = [0; 16];
        let stream = [0xFF, 0xD8, 1, 2, 0xFF, 0xD8, 3, 0xFF, 0xD9];
        let frames = feed_all(&mut framer, &stream, &mut out);
        assert_eq!(frames, [vec![0xFF, 0xD8, 3, 0xFF, 0xD9]]);
        assert_eq!(framer.truncated, 1);
    }

    #[test]
    fn a_frame_larger_than_the_buffer_is_dropped_and_the_next_one_kept() {
        let mut framer = Framer::new();
        let mut out = [0; 5];
        let stream = [0xFF, 0xD8, 1, 2, 3, 4, 0xFF, 0xD9, 0xFF, 0xD8, 0xFF, 0xD9];
        let frames = feed_all(&mut framer, &stream, &mut out);
        assert_eq!(frames, [vec![0xFF, 0xD8, 0xFF, 0xD9]]);
        assert_eq!(framer.overflows, 1);
    }

    #[test]
    fn an_empty_buffer_never_starts_a_frame() {
        let mut framer = Framer::new();
        assert!(feed_all(&mut framer, &[0xFF, 0xD8, 0xFF, 0xD9], &mut []).is_empty());
        assert_eq!(framer.overflows, 0);
    }

    #[test]
    fn reset_forgets_a_half_seen_marker() {
        let mut framer = Framer::new();
        let mut out = [0; 8];
        assert_eq!(framer.feed(&mut [0xFF].into_iter(), &mut out), None);
        framer.reset();
        assert!(feed_all(&mut framer, &[0xD8, 0xFF, 0xD9], &mut out).is_empty());
    }

    /// Feeds `chunks` as the interrupt handler does, with the chunk's index
    /// as the time, and returns when each finished frame started.
    fn start_chunks(chunks: &[&[u8]]) -> Vec<usize> {
        let mut framer = Framer::new();
        let mut out = [0; 8];
        let (mut started, mut starts) = (usize::MAX, Vec::new());
        for (now, chunk) in chunks.iter().enumerate() {
            let mut bytes = chunk.iter().copied();
            loop {
                let done = framer.feed(&mut bytes, &mut out);
                if framer.take_started() {
                    started = now;
                }
                if done.is_none() {
                    break;
                }
                starts.push(started);
            }
        }
        starts
    }

    #[test]
    fn a_frame_starts_in_the_chunk_that_completes_its_soi() {
        let chunks: [&[u8]; 5] = [
            &[9, 0xFF],
            &[0xD8, 1],
            &[2],
            // The end of one frame and the start of the next.
            &[0xFF, 0xD9, 0xFF, 0xD8],
            // The end of that one, then a whole frame.
            &[0xFF, 0xD9, 0xFF, 0xD8, 0xFF, 0xD9],
        ];
        assert_eq!(start_chunks(&chunks), [1, 3, 4]);
    }

    #[test]
    fn a_frame_after_a_cut_off_or_oversized_one_has_its_own_start() {
        let chunks: [&[u8]; 3] = [&[0xFF, 0xD8, 1], &[0xFF, 0xD8, 2], &[0xFF, 0xD9]];
        assert_eq!(start_chunks(&chunks), [1]);
        let chunks: [&[u8]; 3] = [&[0xFF, 0xD8], &[0; 20], &[0xFF, 0xD8, 0xFF, 0xD9]];
        assert_eq!(start_chunks(&chunks), [2]);
    }

    #[test]
    fn reset_forgets_a_start() {
        let mut framer = Framer::new();
        framer.feed(&mut [0xFF, 0xD8].into_iter(), &mut [0; 8]);
        framer.reset();
        assert!(!framer.take_started());
    }

    /// Checks the invariant after every step: the filled buffer is neither
    /// the newest frame nor held by a reader.
    fn check<const N: usize>(slots: &Slots<N>, held: &[usize]) {
        let filling = slots.filling();
        assert!(!held.contains(&filling), "capture fills a held buffer");
        assert_ne!(slots.latest().map(|f| f.slot), Some(filling));
    }

    #[test]
    fn readers_get_the_newest_frame_and_a_slow_reader_costs_frames_not_the_capture() {
        let mut slots = Slots::<3>::new();
        assert_eq!(slots.take(None), None);
        slots.finish(10, 100);
        let first = slots.take(None).unwrap();
        assert_eq!((first.len, first.sequence, first.started), (10, 1, 100));
        check(&slots, &[first.slot]);
        for len in 11..20 {
            slots.finish(len, 0);
            check(&slots, &[first.slot]);
        }
        assert_eq!(slots.replaced, 8);
        let newest = slots.take(Some(first.sequence)).unwrap();
        assert_eq!((newest.len, newest.sequence), (19, 10));
        assert_eq!(slots.take(Some(newest.sequence)), None);
    }

    #[test]
    fn readers_share_a_frame() {
        let mut slots = Slots::<3>::new();
        slots.finish(1, 0);
        let (a, b) = (slots.take(None).unwrap(), slots.take(None).unwrap());
        assert_eq!(a, b);
        slots.finish(2, 0);
        check(&slots, &[a.slot]);
        slots.release(a.slot);
        slots.release(b.slot);
        assert_eq!(slots.replaced, 0);
    }

    #[test]
    fn with_every_other_buffer_held_the_capture_drops_until_one_is_released() {
        let mut slots = Slots::<3>::new();
        slots.finish(1, 0);
        let a = slots.take(None).unwrap();
        slots.finish(2, 0);
        let b = slots.take(Some(a.sequence)).unwrap();
        let filling = slots.filling();
        assert_eq!(slots.finish(3, 0), filling);
        assert_eq!(
            (slots.dropped, slots.latest().unwrap().sequence),
            (1, b.sequence)
        );
        check(&slots, &[a.slot, b.slot]);
        slots.release(a.slot);
        assert_eq!(slots.finish(4, 0), a.slot);
        assert_eq!(slots.latest().unwrap().len, 4);
        check(&slots, &[b.slot]);
    }
}
