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

/// One streaming step from [`Framer::step`].
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum Step {
    /// Input `bytes` ran out while between frames, or while inside a frame
    /// with nothing new staged.
    Idle,
    /// Found a new JPEG `SOI` (`FF D8`). The two `SOI` bytes are emitted at the
    /// start of the next [`Self::Chunk`] or [`Self::Complete`].
    Start,
    /// Staged `0 < n <= stage.len()` bytes of the active frame into
    /// `stage[..n]`; more bytes are expected.
    Chunk(usize),
    /// Staged `0 < n <= stage.len()` final bytes (ending with `FF D9`) into
    /// `stage[..n]`; the frame is complete.
    Complete(usize),
    /// The active frame was cut short (truncated by a new `SOI`, exceeded
    /// `capacity`, or `capacity < 2`); discard it and call [`Framer::step`]
    /// again to process any pending `SOI`.
    Abort,
}

/// Copies the bytes from SOI to EOI into a frame buffer.
#[derive(Debug, Default, Clone)]
pub struct Framer {
    /// Bytes of the current frame emitted so far; `None` between frames.
    /// `Some(0)` means `SOI` was just reported via [`Step::Start`] and its two
    /// marker bytes still need to be staged.
    len: Option<usize>,
    prev: u8,
    /// An SOI was copied since the last [`Self::take_started`].
    started: bool,
    /// A new SOI cut off an unfinished frame in [`Self::step`] and is waiting
    /// to emit [`Step::Start`] after [`Step::Abort`].
    pending_soi: bool,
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
            pending_soi: false,
            overflows: 0,
            truncated: 0,
        }
    }

    /// Forgets a frame in progress, as after a gap in the stream.
    pub fn reset(&mut self) {
        (self.len, self.prev, self.started, self.pending_soi) = (None, 0, false, false);
    }

    /// Whether a frame is currently in progress.
    #[must_use]
    pub const fn in_frame(&self) -> bool {
        self.len.is_some()
    }

    /// Whether a frame started since the last call. Asked after every
    /// [`Self::feed`], it belongs to the frame that call returned, or else to
    /// the one still in progress: `feed` returns at each EOI, before it can
    /// see the next SOI.
    pub fn take_started(&mut self) -> bool {
        core::mem::take(&mut self.started)
    }

    /// Stages bytes from `bytes` into `stage` (`stage.len() >= 2`) for a frame
    /// buffer of `capacity` total bytes, without touching the destination
    /// frame buffer directly.
    ///
    /// This keeps staging in fast internal SRAM and lets the caller burst-copy
    /// only the newly written `[write_pos..write_pos + n]` range into coherent
    /// PSRAM while concurrent cut-through readers read `[0..write_pos]`.
    pub fn step(
        &mut self,
        bytes: &mut impl Iterator<Item = u8>,
        stage: &mut [u8],
        capacity: usize,
    ) -> Step {
        debug_assert!(stage.len() >= 2, "staging buffer must hold at least SOI");
        let Some(mut n) = self.len else {
            if self.pending_soi {
                self.pending_soi = false;
                self.started = true;
                self.len = Some(0);
                return Step::Start;
            }
            let mut prev = self.prev;
            for byte in bytes {
                let marker = prev == 0xFF;
                prev = byte;
                if marker && byte == SOI {
                    self.prev = prev;
                    self.started = true;
                    self.len = Some(0);
                    return Step::Start;
                }
            }
            self.prev = prev;
            return Step::Idle;
        };

        let mut k = 0;
        if n == 0 {
            if capacity < 2 || stage.len() < 2 {
                self.len = None;
                return Step::Abort;
            }
            stage[0] = 0xFF;
            stage[1] = SOI;
            k = 2;
            n = 2;
        }

        let mut prev = self.prev;
        loop {
            if k == stage.len() {
                self.prev = prev;
                self.len = Some(n);
                return Step::Chunk(k);
            }
            let Some(byte) = bytes.next() else {
                self.prev = prev;
                self.len = Some(n);
                return if k > 0 { Step::Chunk(k) } else { Step::Idle };
            };
            let marker = prev == 0xFF;
            prev = byte;
            if marker && byte == SOI {
                self.prev = prev;
                self.truncated += 1;
                self.len = None;
                self.pending_soi = true;
                return Step::Abort;
            }
            if n >= capacity {
                self.prev = prev;
                self.overflows += 1;
                self.len = None;
                return Step::Abort;
            }
            stage[k] = byte;
            k += 1;
            n += 1;
            if marker && byte == EOI {
                self.prev = prev;
                self.len = None;
                return Step::Complete(k);
            }
        }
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

/// An in-progress frame currently filling a buffer and ready for cut-through
/// stream readers.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Active {
    /// Buffer index.
    pub slot: usize,
    /// Capture sequence number (kept when the frame finishes).
    pub sequence: u32,
    /// When the capture saw the frame's SOI marker, on the caller's clock.
    pub started: u64,
}

/// A frame handed to a cut-through stream reader: either still filling
/// (`finished_len == None`) or already complete (`finished_len == Some(len)`).
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Streaming {
    /// Buffer index.
    pub slot: usize,
    /// Capture sequence number.
    pub sequence: u32,
    /// When the capture saw the frame's SOI marker, on the caller's clock.
    pub started: u64,
    /// Final JPEG length if the frame had already completed when taken.
    pub finished_len: Option<usize>,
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
    /// Frames started/finished before it, plus one.
    pub sequence: u32,
    /// The `started` given to [`Slots::finish`].
    pub started: u64,
}

const fn is_newer(seq: u32, than: u32) -> bool {
    seq != than && seq.wrapping_sub(than) <= u32::MAX / 2
}

/// Who owns each of `N` frame buffers: the capture fills at most one, the
/// newest finished frame stays in another until a newer one replaces it, and
/// any number of readers share finished or cut-through streaming buffers.
///
/// Invariant: while a cut-through reader pins the active buffer, the capture
/// only appends to higher offsets of that same frame; once that frame completes
/// or aborts, the capture never reuses or overwrites a buffer with
/// `readers[slot] > 0`, and `filling` is never `latest`.
#[derive(Debug, Clone)]
pub struct Slots<const N: usize> {
    filling: Option<usize>,
    active: Option<Active>,
    active_taken: bool,
    latest: Option<Finished>,
    /// Whether any reader took [`Self::latest`].
    taken: bool,
    readers: [u8; N],
    sequence: u32,
    published: u32,
    /// Finished frames nobody took before a newer one replaced them.
    pub replaced: u32,
    /// Frames thrown away because readers held every buffer.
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
            filling: Some(0),
            active: None,
            active_taken: false,
            latest: None,
            taken: false,
            readers: [0; N],
            sequence: 0,
            published: 0,
            replaced: 0,
            dropped: 0,
        }
    }

    /// The buffer the capture writes (`0` only as a placeholder if every
    /// buffer is currently pinned by readers; check [`Self::try_filling`]).
    #[must_use]
    pub const fn filling(&self) -> usize {
        match self.filling {
            Some(slot) => slot,
            None => 0,
        }
    }

    /// The buffer the capture currently owns for writing, or `None` when every
    /// buffer is pinned by readers.
    #[must_use]
    pub const fn try_filling(&self) -> Option<usize> {
        self.filling
    }

    /// The in-progress frame currently exposed to cut-through readers.
    #[must_use]
    pub const fn active(&self) -> Option<Active> {
        self.active
    }

    /// The newest finished frame.
    #[must_use]
    pub const fn latest(&self) -> Option<Finished> {
        self.latest
    }

    /// Completed frames published since [`Self::new`].
    #[must_use]
    pub const fn published(&self) -> u32 {
        self.published
    }

    fn alloc_free_slot(&mut self) -> Option<usize> {
        let latest_slot = self.latest.map(|f| f.slot);
        if let Some(free) = (0..N).find(|&s| self.readers[s] == 0 && Some(s) != latest_slot) {
            return Some(free);
        }
        if let Some(slot) = latest_slot.filter(|&s| self.readers[s] == 0) {
            if !self.taken {
                self.replaced += 1;
            }
            self.latest = None;
            self.taken = false;
            return Some(slot);
        }
        None
    }

    /// Ensures the capture owns a free unpinned buffer before starting a frame.
    /// If every buffer is still pinned by readers, increments [`Self::dropped`]
    /// and returns `None`.
    pub fn ensure_filling(&mut self) -> Option<usize> {
        if self.filling.is_none() {
            self.filling = self.alloc_free_slot();
            if self.filling.is_none() {
                self.dropped += 1;
            }
        }
        self.filling
    }

    /// Exposes the currently filling buffer to cut-through stream readers once
    /// its initial chunk is in memory, assigning its capture sequence number.
    pub fn publish_stream(&mut self, started: u64) -> Option<Active> {
        let slot = self.filling?;
        if self.active.is_none() {
            self.sequence = self.sequence.wrapping_add(1);
            self.active = Some(Active {
                slot,
                sequence: self.sequence,
                started,
            });
            self.active_taken = false;
        }
        self.active
    }

    /// Publishes a completed frame of `len` bytes in [`Self::try_filling`] and
    /// returns the next buffer to fill (`None` if readers currently pin all `N`
    /// buffers).
    pub fn finish_frame(&mut self, len: usize, started: u64) -> Option<usize> {
        let done = self.filling?;
        let active = self.active.take();
        let active_taken = core::mem::replace(&mut self.active_taken, false);

        if self.readers[done] == 0 {
            let Some(next) = (0..N).find(|&s| s != done && self.readers[s] == 0) else {
                self.dropped += 1;
                return Some(done);
            };
            let sequence = active.map_or_else(
                || {
                    self.sequence = self.sequence.wrapping_add(1);
                    self.sequence
                },
                |a| a.sequence,
            );
            if self.latest.is_some() && !self.taken {
                self.replaced += 1;
            }
            self.published = self.published.wrapping_add(1);
            self.latest = Some(Finished {
                slot: done,
                len,
                sequence,
                started,
            });
            self.taken = active_taken;
            self.filling = Some(next);
            return Some(next);
        }

        // At least one cut-through reader already pins `done`, so the capture
        // must move off `done` and can publish it as `latest` unconditionally.
        let sequence = active.map_or_else(
            || {
                self.sequence = self.sequence.wrapping_add(1);
                self.sequence
            },
            |a| a.sequence,
        );
        if self.latest.is_some() && !self.taken {
            self.replaced += 1;
        }
        self.published = self.published.wrapping_add(1);
        self.latest = Some(Finished {
            slot: done,
            len,
            sequence,
            started,
        });
        self.taken = active_taken;
        self.filling = (0..N).find(|&s| s != done && self.readers[s] == 0);
        self.filling
    }

    /// The capture finished `len` bytes in [`Self::filling`], of a frame that
    /// began at `started` on the caller's clock: publishes them as the newest
    /// frame and returns the buffer to fill next.
    pub fn finish(&mut self, len: usize, started: u64) -> usize {
        self.finish_frame(len, started).unwrap_or(0)
    }

    /// Aborts the in-progress frame. If a cut-through reader already pinned the
    /// filling slot, detaches the capture to a fresh unpinned slot (`None` if
    /// all buffers are currently pinned) so the pinned slot is never touched
    /// again until released.
    pub fn abort(&mut self) -> Option<usize> {
        self.active = None;
        self.active_taken = false;
        if let Some(cur) = self.filling
            && self.readers[cur] == 0
        {
            return Some(cur);
        }
        self.filling = self.alloc_free_slot();
        self.filling
    }

    fn pin_reader(&mut self, slot: usize) {
        self.readers[slot] = self.readers[slot]
            .checked_add(1)
            .expect("slot reader refcount overflow");
    }

    /// A reader takes the newest finished frame if it is newer than `seen`
    /// (`None` for any). Hand it back with [`Self::release`].
    pub fn take(&mut self, seen: Option<u32>) -> Option<Finished> {
        let latest = self
            .latest
            .filter(|f| seen.is_none_or(|s| is_newer(f.sequence, s)))?;
        self.pin_reader(latest.slot);
        self.taken = true;
        Some(latest)
    }

    /// A cut-through reader takes the active in-progress frame (or the newest
    /// finished frame when nothing newer is in flight) if it is newer than
    /// `seen`. Hand it back with [`Self::release`].
    pub fn take_stream(&mut self, seen: Option<u32>) -> Option<Streaming> {
        if let Some(active) = self
            .active
            .filter(|a| seen.is_none_or(|s| is_newer(a.sequence, s)))
        {
            self.pin_reader(active.slot);
            self.active_taken = true;
            return Some(Streaming {
                slot: active.slot,
                sequence: active.sequence,
                started: active.started,
                finished_len: None,
            });
        }
        let latest = self
            .latest
            .filter(|f| self.active.is_none() && seen.is_none_or(|s| is_newer(f.sequence, s)))?;
        self.pin_reader(latest.slot);
        self.taken = true;
        Some(Streaming {
            slot: latest.slot,
            sequence: latest.sequence,
            started: latest.started,
            finished_len: Some(latest.len),
        })
    }

    /// A reader is done with `slot`.
    pub fn release(&mut self, slot: usize) {
        self.readers[slot] = self.readers[slot]
            .checked_sub(1)
            .expect("slot reader refcount underflow");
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

    fn step_all(
        framer: &mut Framer,
        chunks: &[&[u8]],
        stage_cap: usize,
        out_cap: usize,
    ) -> (Vec<Vec<u8>>, u32) {
        let mut stage = vec![0u8; stage_cap];
        let mut cur = Vec::new();
        let mut completed = Vec::new();
        let mut aborts = 0u32;
        for chunk in chunks {
            let mut bytes = chunk.iter().copied();
            loop {
                match framer.step(&mut bytes, &mut stage, out_cap) {
                    Step::Idle => break,
                    Step::Start => cur.clear(),
                    Step::Chunk(n) => cur.extend_from_slice(&stage[..n]),
                    Step::Complete(n) => {
                        cur.extend_from_slice(&stage[..n]);
                        completed.push(core::mem::take(&mut cur));
                    }
                    Step::Abort => {
                        aborts += 1;
                        cur.clear();
                    }
                }
            }
        }
        (completed, aborts)
    }

    #[test]
    fn step_stages_frames_across_any_chunk_and_staging_sizes() {
        let stream = [
            0, 0xFF, 0xFF, 0xD8, 1, 2, 0xFF, 0, 3, 0xFF, 0xD9, 8, 0xFF, 0xD8, 0xFF, 0xD9, 9,
        ];
        let expected = vec![
            vec![0xFF, 0xD8, 1, 2, 0xFF, 0, 3, 0xFF, 0xD9],
            vec![0xFF, 0xD8, 0xFF, 0xD9],
        ];
        for chunk_len in 1..=stream.len() {
            let parts: Vec<&[u8]> = stream.chunks(chunk_len).collect();
            for stage_cap in [2, 3, 4, 7, 32] {
                let mut framer = Framer::new();
                let (got, aborts) = step_all(&mut framer, &parts, stage_cap, 9);
                assert_eq!(got, expected, "chunk_len={chunk_len} stage_cap={stage_cap}");
                assert_eq!((aborts, framer.overflows, framer.truncated), (0, 0, 0));
            }
        }
    }

    #[test]
    fn step_aborts_on_truncation_and_overflow_and_recovers_on_next_soi() {
        // Truncated frame (no EOI before next SOI), then oversized frame (> 6 bytes),
        // then an exact-fit 6-byte frame.
        let stream = [
            0xFF, 0xD8, 1, 2, // truncated by next SOI:
            0xFF, 0xD8, 10, 11, 12, 0xFF, 0xD9, // 7 bytes > out_cap 6 -> overflow!
            0xFF, 0xD8, 21, 22, 0xFF, 0xD9, // 6 bytes == out_cap 6 -> valid!
        ];
        for chunk_len in [1, 2, 3, 5, stream.len()] {
            let parts: Vec<&[u8]> = stream.chunks(chunk_len).collect();
            let mut framer = Framer::new();
            let (got, aborts) = step_all(&mut framer, &parts, 3, 6);
            assert_eq!(got, [vec![0xFF, 0xD8, 21, 22, 0xFF, 0xD9]]);
            assert_eq!(aborts, 2);
            assert_eq!((framer.truncated, framer.overflows), (1, 1));
        }

        // Zero capacity aborts without counting as an overflow.
        let mut framer = Framer::new();
        let (got, aborts) = step_all(&mut framer, &[&[0xFF, 0xD8, 0xFF, 0xD9]], 4, 0);
        assert!(got.is_empty());
        assert_eq!((aborts, framer.overflows, framer.truncated), (1, 0, 0));
    }

    #[test]
    fn cut_through_pinning_prevents_overwrite_on_complete_and_abort() {
        let mut slots = Slots::<3>::new();
        assert_eq!(slots.try_filling(), Some(0));

        // Frame 1 starts streaming in slot 0 and is pinned by a cut-through reader.
        let active1 = slots.publish_stream(100).unwrap();
        assert_eq!((active1.slot, active1.sequence), (0, 1));
        let s1 = slots.take_stream(None).unwrap();
        assert_eq!((s1.slot, s1.sequence, s1.finished_len), (0, 1, None));
        // Taking again with `seen = Some(1)` yields nothing, never an older frame.
        assert_eq!(slots.take_stream(Some(1)), None);

        // Frame 1 finishes at 5000 bytes while `s1` still pins slot 0:
        // slot 0 becomes `latest` with the SAME sequence 1, capture moves to slot 1.
        assert_eq!(slots.finish_frame(5000, 100), Some(1));
        assert_eq!(slots.published(), 1);
        assert_eq!(
            slots.latest(),
            Some(Finished {
                slot: 0,
                len: 5000,
                sequence: 1,
                started: 100,
            })
        );
        check(&slots, &[s1.slot]);

        // Frame 2 starts streaming in slot 1, gets pinned by a reader, then ABORTS!
        let _ = slots.publish_stream(200).unwrap();
        let s2 = slots.take_stream(Some(1)).unwrap();
        assert_eq!((s2.slot, s2.sequence, s2.finished_len), (1, 2, None));
        // Aborting Frame 2 must NOT touch slot 1 (pinned by s2) or slot 0 (pinned by s1),
        // moving capture cleanly to slot 2, and `take_stream(Some(2))` must NOT hand back old frame 1!
        assert_eq!(slots.abort(), Some(2));
        assert_eq!(slots.latest().unwrap().sequence, 1);
        assert_eq!(slots.take_stream(Some(2)), None);
        assert_eq!(slots.take(Some(2)), None);
        check(&slots, &[s1.slot, s2.slot]);

        // Even if a 3rd reader pins slot 2 and it aborts (all 3 slots pinned!),
        // `try_filling` becomes `None` instead of overwriting any pinned slot,
        // then recovers as soon as any reader drops.
        let _ = slots.publish_stream(300).unwrap();
        let s3 = slots.take_stream(Some(2)).unwrap();
        assert_eq!((s3.slot, s3.sequence), (2, 3));
        assert_eq!(slots.abort(), None);
        assert_eq!(slots.try_filling(), None);
        assert_eq!(slots.ensure_filling(), None);
        assert_eq!(slots.dropped, 1);

        slots.release(s2.slot);
        assert_eq!(slots.ensure_filling(), Some(1));
        slots.release(s1.slot);
        slots.release(s3.slot);

        // Next completed frame gets sequence 4 and can be taken as a finished fallback by `take_stream`.
        assert!(slots.finish_frame(8192, 400).is_some());
        let s4 = slots.take_stream(Some(3)).unwrap();
        assert_eq!((s4.sequence, s4.finished_len), (4, Some(8192)));
        slots.release(s4.slot);
    }

    #[test]
    #[should_panic(expected = "slot reader refcount overflow")]
    fn reader_refcount_overflow_panics_instead_of_wrapping() {
        let mut slots = Slots::<3>::new();
        slots.finish(1, 0);
        for _ in 0..=u8::MAX {
            let _ = slots.take(None).unwrap();
        }
    }
}
