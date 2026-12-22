//! Video fragmentation layer (Phase 5).
//!
//! One H.264 frame is too big for a single QUIC datagram (1440p
//! keyframes are hundreds of KB), so frames are split into fragments
//! that ride the existing media datagram format with FLAG_VIDEO set.
//!
//! Wire layout of the video payload (after the 11-byte media header,
//! all big-endian):
//!   [0..4]    frame_id: u32        (sender-scoped, monotonically increasing)
//!   [4..6]    frag_idx: u16        (0-based index within the frame)
//!   [6..8]    frag_count: u16      (total fragments in this frame)
//!   [8]       flags: u8            (bit 0 = keyframe)
//!   [9..]     data
//!
//! Media datagram `seq` counters are per-path (audio lives inside the
//! client's send pipeline; video senders keep a local counter starting
//! at 0x8000) — receivers discriminate on FLAG_VIDEO before consulting
//! seq, so the two spaces never interact. Audio jitter/loss paths
//! never see video datagrams.

use crate::media::MTU_SAFE_DATAGRAM_SIZE;

/// Video fragment sub-header length.
pub const VIDEO_HEADER_LEN: usize = 9;

/// Maximum payload bytes per video fragment (after both headers).
/// Sized for MTU_SAFE_DATAGRAM_SIZE — fragments must survive a
/// collapsed path-MTU estimate, not just a healthy loopback (6e).
pub const MAX_FRAGMENT_PAYLOAD: usize =
    MTU_SAFE_DATAGRAM_SIZE - crate::media::HEADER_LEN - VIDEO_HEADER_LEN;

/// Video fragment flags.
pub const FRAG_KEYFRAME: u8 = 1 << 0;
/// 7h HD: frame-rate hint — set when the sender's cadence is above ~45
/// fps (a hardware encoder at 1080p60/1440p60; the software profile is
/// 30). The bitstream itself carries the rate in its SPS VUI, but the
/// consumers of this header are raw-frame viewers (mpv's rawvideo
/// demuxer needs a nominal fps, and a 60 fps stream announced as 30
/// plays at half speed) and diagnostics that should not have to parse
/// H.264 to know how fast a stream is running.
///
/// Additive by construction: senders that predate it leave the bit
/// clear (⇒ 30 fps, which is what they sent), receivers that predate it
/// ignore it.
pub const FRAG_HIGH_RATE: u8 = 1 << 1;

/// This fragment is a member of the sender's second copy of a
/// keyframe. The assembler stores in-progress copies normally (a copy
/// can replace a lost original), but once the frame is complete a
/// flagged copy is never allowed to start a new partial frame.
pub const FRAG_COPY: u8 = 1 << 2;

/// Hard cap on one frame's fragment count. A 4K IDR is a few hundred
/// fragments; 8192 leaves room for a very large one while refusing a
/// sender that would otherwise make the assembler allocate a map of
/// 65k entries.
pub const MAX_FRAME_FRAGMENTS: u16 = 8192;

/// Hard cap on the bytes one frame may accumulate. Generous (a 4K
/// keyframe is around 1 MB), but bounded: a broken or hostile sender
/// must not be able to grow a receiver's memory without limit.
pub const MAX_FRAME_BYTES: usize = 12 * 1024 * 1024;

/// Nominal frame rate implied by a fragment's rate hint.
pub fn hinted_frame_rate(high_rate: bool) -> f32 {
    if high_rate { 60.0 } else { 30.0 }
}

/// A single video fragment ready to be wrapped in a media datagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFragment<'a> {
    pub frame_id: u32,
    pub frag_idx: u16,
    pub frag_count: u16,
    pub keyframe: bool,
    /// 7h: see [`FRAG_HIGH_RATE`].
    pub high_rate: bool,
    /// See [`FRAG_COPY`].
    pub copy: bool,
    pub data: &'a [u8],
}

/// Encode a video fragment payload (the media layer wraps this with its
/// own header and FLAG_VIDEO).
pub fn encode_fragment(
    frame_id: u32,
    frag_idx: u16,
    frag_count: u16,
    keyframe: bool,
    high_rate: bool,
    data: &[u8],
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(VIDEO_HEADER_LEN + data.len());
    buf.extend_from_slice(&frame_id.to_be_bytes());
    buf.extend_from_slice(&frag_idx.to_be_bytes());
    buf.extend_from_slice(&frag_count.to_be_bytes());
    let mut flags = if keyframe { FRAG_KEYFRAME } else { 0 };
    if high_rate {
        flags |= FRAG_HIGH_RATE;
    }
    buf.push(flags);
    buf.extend_from_slice(data);
    buf
}

/// Decode a video fragment from a media datagram payload.
pub fn decode_fragment(payload: &[u8]) -> Result<VideoFragment<'_>, &'static str> {
    if payload.len() < VIDEO_HEADER_LEN {
        return Err("video fragment too short");
    }
    let frag_count = u16::from_be_bytes([payload[6], payload[7]]);
    let frag_idx = u16::from_be_bytes([payload[4], payload[5]]);
    if frag_count == 0 {
        return Err("fragment count must be nonzero");
    }
    if frag_count > MAX_FRAME_FRAGMENTS {
        return Err("fragment count exceeds the frame cap");
    }
    if frag_idx >= frag_count {
        return Err("fragment index out of range");
    }
    Ok(VideoFragment {
        frame_id: u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]),
        frag_idx,
        frag_count,
        keyframe: payload[8] & FRAG_KEYFRAME != 0,
        high_rate: payload[8] & FRAG_HIGH_RATE != 0,
        copy: payload[8] & FRAG_COPY != 0,
        data: &payload[VIDEO_HEADER_LEN..],
    })
}

/// Return a copy of a media datagram with [`FRAG_COPY`] set in its
/// video flags. The second pass of a duplicated keyframe uses this.
///
/// The flags byte sits at `HEADER_LEN + VIDEO_HEADER_LEN - 1` (the last
/// byte of the video sub-header). A datagram too short to carry it is
/// returned unchanged; every caller feeds datagrams produced by
/// [`fragment_frame_with_max`].
pub fn mark_copy(datagram: &[u8]) -> Vec<u8> {
    let mut out = datagram.to_vec();
    let flags = crate::media::HEADER_LEN + VIDEO_HEADER_LEN - 1;
    if out.len() > flags {
        out[flags] |= FRAG_COPY;
    }
    out
}

/// Splits one encoded H.264 frame into fragments, each pre-wrapped with
/// the full media header (11 bytes) + video header (9), ready for
/// `conn.send_datagram`. `seq` starts at `first_seq` and increments per
/// fragment; `timestamp` is the frame's capture timestamp (same clock
/// as audio timestamps — sender's 48 kHz sample count at capture time).
pub fn fragment_frame(
    frame_id: u32,
    keyframe: bool,
    frame_data: &[u8],
    first_seq: u16,
    timestamp: u32,
    sender_id: u32,
) -> Vec<Vec<u8>> {
    fragment_frame_with_max(
        frame_id,
        keyframe,
        frame_data,
        first_seq,
        timestamp,
        sender_id,
        MAX_FRAGMENT_PAYLOAD,
        false,
    )
}

/// 7h: `fragment_frame` with an explicit payload budget.
///
/// Why it exists: MAX_FRAGMENT_PAYLOAD is compiled in, but the path-MTU
/// estimate a live QUIC connection reports can be *lower* than that —
/// quinn collapses it to the 1200-byte floor after sustained loss (the
/// 6e notes record exactly that), and then every full-size fragment is
/// rejected with TooLarge by the local send path. The sender asks the
/// connection for its current budget rather than assuming the constant.
/// Lowering the budget only means more fragments; the assembler is
/// index-based and does not care.
// Eight arguments, deliberately: this is the wire layout spelled out
// (ids, cadence hint, seq, timestamp, budget), and a params struct here
// would only move the same list one line up. Same convention as the
// bridge's share entry point (voice.rs).
#[allow(clippy::too_many_arguments)]
pub fn fragment_frame_with_max(
    frame_id: u32,
    keyframe: bool,
    frame_data: &[u8],
    first_seq: u16,
    timestamp: u32,
    sender_id: u32,
    max_payload: usize,
    // 7h HD: sender cadence above ~45 fps (see FRAG_HIGH_RATE).
    high_rate: bool,
) -> Vec<Vec<u8>> {
    let max_payload = max_payload.max(1);
    let frag_count = frame_data.len().div_ceil(max_payload).max(1);
    let frag_count = frag_count.min(u16::MAX as usize) as u16;
    let mut out = Vec::with_capacity(frag_count as usize);
    // chunks() on an empty slice yields NOTHING — special-case so an
    // empty frame still produces one fragment (codecs do emit such).
    let mut chunks: Vec<&[u8]> = frame_data.chunks(max_payload).collect();
    if chunks.is_empty() {
        chunks.push(&[]);
    }
    // 7h: the codec id rides the media flag bits, so a receiver can
    // refuse a stream it cannot decode instead of showing nothing.
    let flags =
        crate::media::with_video_codec(crate::media::FLAG_VIDEO, crate::media::VIDEO_CODEC_H264);
    for (idx, chunk) in chunks.into_iter().take(frag_count as usize).enumerate() {
        let payload = encode_fragment(frame_id, idx as u16, frag_count, keyframe, high_rate, chunk);
        out.push(crate::media::encode(
            flags,
            first_seq.wrapping_add(idx as u16),
            timestamp,
            sender_id,
            &payload,
        ));
    }
    out
}

/// Reassembles video fragments into complete frames.
///
/// The classic drop-until-IDR rule: if any fragment of a frame is lost,
/// the frame (and all subsequent non-keyframes that depend on it) is
/// discarded. Only after a fresh keyframe arrives does decoding resume.
/// This mirrors what hardware decoders do with corrupted reference chains.
pub struct VideoAssembler {
    /// Fragments of the current in-progress frame, by index.
    current: std::collections::HashMap<u16, Vec<u8>>,
    current_frame_id: Option<u32>,
    current_frag_count: u16,
    /// Bytes held in `current`, for [`MAX_FRAME_BYTES`].
    current_bytes: usize,
    /// The most recently completed frame id. Every later fragment with
    /// an id at or below this is a duplicate/straggler, not a new frame.
    completed_frame: Option<u32>,
    current_is_keyframe: bool,
    /// 7h: rate hint of the in-progress frame (from its fragments).
    current_high_rate: bool,
    /// Set when a frame was dropped due to loss; cleared on keyframe.
    waiting_for_keyframe: bool,
    /// Completed frames ready for the caller, in order.
    output: std::collections::VecDeque<AssembledFrame>,
    /// Frames fully reassembled (stat).
    pub frames_completed: u64,
    /// Frames dropped due to fragment loss (stat).
    pub frames_dropped: u64,
    /// Fragments dropped because we're waiting for a keyframe (stat).
    pub fragments_skipped: u64,
    /// Fragments ignored because their frame had already completed
    /// (the sender's second keyframe pass, or a late reordered
    /// original). Stat only.
    pub duplicates_ignored: u64,
    /// 6e window counters for gap_rate_permille: frames displayed /
    /// frames known-missed since the last read.
    win_completed: u64,
    win_missed: u64,
    /// Frame ids already counted as missed in the current loss epoch —
    /// dedupe: one count per frame despite many skipped fragments.
    /// Cleared whenever a keyframe fragment begins a frame (new epoch).
    missed_ids: std::collections::HashSet<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssembledFrame {
    pub frame_id: u32,
    pub keyframe: bool,
    /// 7h: sender cadence above ~45 fps (see [`FRAG_HIGH_RATE`]).
    pub high_rate: bool,
    pub data: Vec<u8>,
}

impl VideoAssembler {
    pub fn new() -> Self {
        Self {
            current: std::collections::HashMap::new(),
            current_frame_id: None,
            current_frag_count: 0,
            current_bytes: 0,
            completed_frame: None,
            current_is_keyframe: false,
            current_high_rate: false,
            waiting_for_keyframe: true,
            output: std::collections::VecDeque::new(),
            frames_completed: 0,
            frames_dropped: 0,
            fragments_skipped: 0,
            duplicates_ignored: 0,
            win_completed: 0,
            win_missed: 0,
            missed_ids: std::collections::HashSet::new(),
        }
    }

    /// Feed one decoded video fragment. Completed frames appear in
    /// `pop_frame()`.
    pub fn push_fragment(&mut self, frag: VideoFragment<'_>) {
        // Frame ids are scoped to one encoder epoch. A server-transcoded
        // tier restarts at 0 while the original stream may be at 75; a
        // fresh share does the same. Without this reset every tier
        // fragment would look like a straggler and the switch would
        // never display. A late original of the SAME first frame is
        // guarded by `done != 0`: that frame already completed, so a
        // keyframe-zero after it is a new epoch, not a copy.
        if frag.keyframe
            && frag.frame_id == 0
            && !frag.copy
            && self.completed_frame.is_some_and(|done| done != 0)
        {
            self.reset_epoch();
        }
        // A duplicated keyframe fragment or a late original belongs to
        // a frame that has already been assembled. Treating it as a new
        // frame would start a one-fragment partial frame, which the next
        // delta would then report as loss. This is what makes the
        // sender's second keyframe pass safe.
        if let Some(done) = self.completed_frame
            && frag.frame_id <= done
        {
            self.duplicates_ignored += 1;
            return;
        }
        // Accept fragments for the current frame in ANY order — the
        // network reorders, and completion is set-based, not sequence-based.
        if self.waiting_for_keyframe {
            if frag.keyframe {
                // Any keyframe fragment can begin recovery: start the
                // frame fresh (earlier same-frame fragments were skipped
                // and are lost — the frame may still complete if all
                // remaining fragments arrive).
                self.waiting_for_keyframe = false;
                self.start_frame(&frag);
                self.store_fragment(frag);
            } else {
                self.fragments_skipped += 1;
                self.note_missed(frag.frame_id);
            }
            return;
        }

        match self.current_frame_id {
            Some(id) if id == frag.frame_id => self.store_fragment(frag),
            Some(old) => {
                // New frame started before the current completed: loss.
                self.frames_dropped += 1;
                if frag.keyframe {
                    self.note_missed(old);
                    self.start_frame(&frag);
                    self.store_fragment(frag);
                } else {
                    // Hygiene: drop the partial frame's fragments so
                    // nothing of it lingers (start_frame also clears,
                    // but only when a keyframe eventually arrives).
                    self.current.clear();
                    self.current_frame_id = None;
                    self.waiting_for_keyframe = true;
                    self.fragments_skipped += 1;
                    self.note_missed(old);
                    self.note_missed(frag.frame_id);
                }
            }
            None => {
                // Previous frame completed cleanly (or fresh start that
                // already passed the keyframe gate): any frame may begin,
                // delta or keyframe. Requiring a keyframe here would drop
                // every delta after every completed frame.
                self.start_frame(&frag);
                self.store_fragment(frag);
            }
        }
    }

    /// A fresh encoder epoch starts its frame ids at 0. Drop the old
    /// in-progress state but keep completed output and statistics; the
    /// consumer still has to display frames already assembled behind
    /// the switch.
    fn reset_epoch(&mut self) {
        self.current.clear();
        self.current_frame_id = None;
        self.current_bytes = 0;
        self.completed_frame = None;
        self.waiting_for_keyframe = false;
    }

    fn start_frame(&mut self, frag: &VideoFragment<'_>) {
        // A keyframe fragment begins a new loss epoch: the dedupe set
        // resets (its counts are already banked in win_missed).
        if frag.keyframe {
            self.missed_ids.clear();
        }
        self.current.clear();
        self.current_bytes = 0;
        self.current_frame_id = Some(frag.frame_id);
        self.current_frag_count = frag.frag_count;
        self.current_is_keyframe = frag.keyframe;
        self.current_high_rate = frag.high_rate;
    }

    /// Count a frame as never-displayable, deduped by frame_id within
    /// the current loss epoch.
    fn note_missed(&mut self, frame_id: u32) {
        if self.missed_ids.insert(frame_id) {
            self.win_missed += 1;
        }
    }

    fn store_fragment(&mut self, frag: VideoFragment<'_>) {
        let previous = self.current.insert(frag.frag_idx, frag.data.to_vec());
        self.current_bytes += frag.data.len();
        if let Some(old) = previous {
            self.current_bytes -= old.len();
        }
        // Bound memory independently of the fragment-count cap: a
        // sender can claim a legal fragment count and still send huge
        // fragments. Dropping the frame is the same path as a loss.
        if self.current_bytes > MAX_FRAME_BYTES {
            let id = self.current_frame_id.unwrap_or(frag.frame_id);
            self.current.clear();
            self.current_frame_id = None;
            self.current_bytes = 0;
            self.waiting_for_keyframe = true;
            self.frames_dropped += 1;
            self.note_missed(id);
            return;
        }
        if self.current.len() == self.current_frag_count as usize {
            // Frame complete: concatenate in order.
            let frame_id = self.current_frame_id.unwrap();
            let mut data = Vec::with_capacity(self.current_bytes);
            for idx in 0..self.current_frag_count {
                // Unwrap: len == frag_count guarantees every idx present.
                if let Some(part) = self.current.get(&idx) {
                    data.extend_from_slice(part);
                }
            }
            let frame = AssembledFrame {
                frame_id,
                keyframe: self.current_is_keyframe,
                high_rate: self.current_high_rate,
                data,
            };
            self.output.push_back(frame);
            self.frames_completed += 1;
            self.win_completed += 1;
            self.current.clear();
            self.current_frame_id = None;
            self.current_bytes = 0;
            // Every later fragment for this id — the flagged second
            // copy, or a reordered original — is a duplicate.
            self.completed_frame = Some(frame_id);
        }
    }

    /// True while the assembler has dropped a frame and is waiting for
    /// a keyframe. The viewer uses this to request an IDR immediately
    /// instead of waiting for the sender's intra period.
    pub fn needs_keyframe(&self) -> bool {
        self.waiting_for_keyframe
    }

    /// Force the assembler back into drop-until-keyframe mode. Called
    /// when the decoder is rebuilt after an error: the new decoder has no
    /// reference frames, so feeding it a delta would only produce noise.
    pub fn require_keyframe(&mut self) {
        if let Some(id) = self.current_frame_id {
            self.frames_dropped += 1;
            self.note_missed(id);
        }
        self.current.clear();
        self.current_frame_id = None;
        self.current_bytes = 0;
        self.waiting_for_keyframe = true;
    }

    /// Pop one completed frame, if any.
    pub fn pop_frame(&mut self) -> Option<AssembledFrame> {
        self.output.pop_front()
    }

    /// 6.9 3b: completed frames currently awaiting the decode drain.
    pub fn output_len(&self) -> usize {
        self.output.len()
    }

    /// 6.9 3b: index of the LAST keyframe in the completed-frame
    /// output, if any. Pre-decode skip gate: when the display consumer
    /// is behind, frames older than this keyframe are safe to discard
    /// undecoded — the keyframe rebases every reference they'd need.
    pub fn last_keyframe_output_index(&self) -> Option<usize> {
        self.output.iter().rposition(|f| f.keyframe)
    }

    /// 6.9 3b: count a frame discarded pre-decode into the gap window —
    /// a receiver too slow to decode IS loss signal for the sender's
    /// ladder (Robust = smaller frames + IDR re-pokes, both help).
    pub fn note_missed_frame(&mut self, frame_id: u32) {
        self.note_missed(frame_id);
    }

    /// 6e: video loss signal for the sender's bitrate ladder — the
    /// share of frames that could NOT be displayed over the window
    /// (aborted frames + skip cascades, deduped by frame_id), in
    /// permille. Resets the window on read. Frames whose fragments
    /// were ALL lost are invisible to the assembler — the metric
    /// undercounts true loss, never overcounts.
    pub fn gap_rate_permille(&mut self) -> u32 {
        let total = self.win_completed + self.win_missed;
        let rate = if total == 0 {
            0
        } else {
            ((self.win_missed as f64 / total as f64) * 1000.0).round() as u32
        };
        self.win_completed = 0;
        self.win_missed = 0;
        rate
    }
}

impl Default for VideoAssembler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fragments(frame_id: u32, keyframe: bool, data: &[u8], first_seq: u16) -> Vec<Vec<u8>> {
        fragment_frame(frame_id, keyframe, data, first_seq, 0, 42)
    }

    fn decode_all(dgs: &[Vec<u8>]) -> Vec<VideoFragment<'_>> {
        dgs.iter()
            .map(|dg| {
                let m = crate::media::decode(dg).unwrap();
                assert!(m.flags & crate::media::FLAG_VIDEO != 0);
                decode_fragment(m.payload).unwrap()
            })
            .collect()
    }

    #[test]
    fn fragment_roundtrip() {
        let data: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
        let dgs = fragments(7, true, &data, 100);
        assert_eq!(dgs.len(), 3); // 3000 / 1179 = 2.55 → 3
        for (i, dg) in dgs.iter().enumerate() {
            let m = crate::media::decode(dg).unwrap();
            assert_eq!(m.seq, 100 + i as u16);
            // 7h: the codec id rides every video fragment's flag bits.
            assert_eq!(
                crate::media::video_codec(m.flags),
                crate::media::VIDEO_CODEC_H264
            );
        }
        let frags = decode_all(&dgs);
        let mut asm = VideoAssembler::new();
        for f in frags {
            asm.push_fragment(f);
        }
        let frame = asm.pop_frame().unwrap();
        assert_eq!(frame.data, data);
        assert!(frame.keyframe);
        assert_eq!(frame.frame_id, 7);
        assert_eq!(asm.frames_completed, 1);
    }

    #[test]
    fn smaller_budget_yields_more_fragments_that_reassemble_identically() {
        // 7h: a collapsed path-MTU estimate lowers the payload budget at
        // runtime. Reassembly must be bit-identical regardless of how
        // many fragments that takes.
        let data: Vec<u8> = (0..5000u32).map(|i| (i % 253) as u8).collect();
        let dgs = fragment_frame_with_max(9, true, &data, 0, 0, 42, 512, false);
        assert_eq!(dgs.len(), 10); // 5000 / 512 = 9.76 → 10
        let frags = decode_all(&dgs);
        let mut asm = VideoAssembler::new();
        for f in frags {
            asm.push_fragment(f);
        }
        let frame = asm.pop_frame().unwrap();
        assert_eq!(frame.data, data);
        assert!(frame.keyframe);
    }

    #[test]
    fn high_rate_hint_rides_the_flags_and_reaches_the_assembled_frame() {
        // 7h HD: a 60 fps sender sets FRAG_HIGH_RATE. Old receivers
        // ignore the bit, and a frame whose fragments disagree (only
        // possible if two senders race on one frame id) still assembles
        // — the hint is advisory, never a validity condition.
        let dgs = fragment_frame_with_max(5, true, &[1, 2, 3], 0, 0, 42, 1024, true);
        let frags = decode_all(&dgs);
        assert!(
            frags.iter().all(|f| f.high_rate),
            "every fragment carries it"
        );
        let mut asm = VideoAssembler::new();
        for f in frags {
            asm.push_fragment(f);
        }
        let frame = asm.pop_frame().unwrap();
        assert!(frame.high_rate, "the assembled frame reports the cadence");
        assert_eq!(hinted_frame_rate(frame.high_rate), 60.0);

        // Default path: no hint ⇒ 30 fps, which is what every pre-7h
        // sender is.
        let dgs = fragments(6, true, &[4, 5, 6], 10);
        let mut asm = VideoAssembler::new();
        for f in decode_all(&dgs) {
            asm.push_fragment(f);
        }
        let frame = asm.pop_frame().unwrap();
        assert!(!frame.high_rate);
        assert_eq!(hinted_frame_rate(frame.high_rate), 30.0);
    }

    #[test]
    fn empty_frame_single_fragment() {
        let dgs = fragments(1, true, &[], 0);
        assert_eq!(dgs.len(), 1);
        let frags = decode_all(&dgs);
        let mut asm = VideoAssembler::new();
        asm.push_fragment(frags[0].clone());
        let frame = asm.pop_frame().unwrap();
        assert!(frame.data.is_empty());
        assert!(frame.keyframe);
    }

    #[test]
    fn fragment_loss_drops_frame_and_requires_keyframe() {
        let keyframe: Vec<u8> = vec![0xAA; 2000];
        let delta1: Vec<u8> = vec![0xBB; 1500];
        let delta2: Vec<u8> = vec![0xCC; 2500];

        let mut all_dgs = fragments(0, true, &keyframe, 0);
        all_dgs.extend(fragments(1, false, &delta1, 10));
        all_dgs.extend(fragments(2, false, &delta2, 20));

        // Decode, then drop fragment 1 of delta1 (frame_id 1).
        let mut frags = decode_all(&all_dgs);
        frags.retain(|f| !(f.frame_id == 1 && f.frag_idx == 1));

        let mut asm = VideoAssembler::new();
        for f in frags {
            asm.push_fragment(f);
        }

        // Keyframe completed; delta1 dropped; delta2 skipped (no keyframe).
        assert_eq!(asm.frames_completed, 1);
        assert_eq!(asm.frames_dropped, 1);
        assert!(asm.fragments_skipped >= 1);
        // Only the keyframe comes out.
        let frames = asm.pop_frame().unwrap();
        assert_eq!(frames.data, keyframe);
        assert!(asm.pop_frame().is_none());
    }

    #[test]
    fn recovery_after_keyframe() {
        let key1: Vec<u8> = vec![0x11; 1000];
        let delta: Vec<u8> = vec![0x22; 1000];
        let key2: Vec<u8> = vec![0x33; 1000];

        // key1, delta (loss), key2: assembler recovers on key2.
        let mut dgs = fragments(0, true, &key1, 0);
        dgs.extend(fragments(1, false, &delta, 5));
        dgs.extend(fragments(2, true, &key2, 10));

        let mut frags = decode_all(&dgs);
        // Lose both fragments of the delta entirely.
        frags.retain(|f| f.frame_id != 1);

        let mut asm = VideoAssembler::new();
        for f in frags {
            asm.push_fragment(f);
        }
        assert_eq!(asm.frames_completed, 2);
        let f1 = asm.pop_frame().unwrap();
        let f2 = asm.pop_frame().unwrap();
        assert_eq!(f1.data, key1);
        assert_eq!(f2.data, key2);
    }

    #[test]
    fn rejects_malformed() {
        assert!(decode_fragment(&[0u8; 5]).is_err()); // too short
        let mut f = encode_fragment(1, 2, 3, false, false, &[0xFF; 10]);
        f[6..8].copy_from_slice(&0u16.to_be_bytes()); // frag_count = 0
        assert!(decode_fragment(&f).is_err());
        let f = encode_fragment(1, 5, 3, false, false, &[0xFF; 10]); // idx >= count
        assert!(decode_fragment(&f).is_err());
    }

    #[test]
    fn duplicated_keyframe_completes_once() {
        // The sender sends an IDR twice; every copy after completion
        // must be ignored, and the next delta must still be accepted.
        let data: Vec<u8> = (0..2600u32).map(|i| (i % 249) as u8).collect();
        let dgs = fragments(4, true, &data, 0);
        let mut asm = VideoAssembler::new();
        for f in decode_all(&dgs) {
            asm.push_fragment(f);
        }
        for dg in &dgs {
            let copy = mark_copy(dg);
            let m = crate::media::decode(&copy).unwrap();
            asm.push_fragment(decode_fragment(m.payload).unwrap());
        }
        assert_eq!(asm.frames_completed, 1, "the copies are not a frame");
        assert_eq!(asm.duplicates_ignored, dgs.len() as u64);
        assert_eq!(asm.pop_frame().unwrap().data, data);
        assert!(asm.pop_frame().is_none());

        // A following delta (frame 5) starts normally.
        let delta = vec![0x42; 1200];
        for f in decode_all(&fragments(5, false, &delta, 20)) {
            asm.push_fragment(f);
        }
        assert_eq!(asm.pop_frame().unwrap().data, delta);
    }

    #[test]
    fn a_copy_recovers_a_lost_original() {
        let data: Vec<u8> = (0..3600u32).map(|i| (i % 241) as u8).collect();
        let dgs = fragments(8, true, &data, 0);
        let mut asm = VideoAssembler::new();
        for (i, dg) in dgs.iter().enumerate() {
            if i == 1 {
                continue; // lose this original
            }
            let m = crate::media::decode(dg).unwrap();
            asm.push_fragment(decode_fragment(m.payload).unwrap());
        }
        // The flagged copy fills the missing index and completes the frame.
        let copy = mark_copy(&dgs[1]);
        let m = crate::media::decode(&copy).unwrap();
        let frag = decode_fragment(m.payload).unwrap();
        assert!(frag.copy);
        asm.push_fragment(frag);
        assert_eq!(asm.frames_completed, 1);
        assert_eq!(asm.pop_frame().unwrap().data, data);
    }

    #[test]
    fn late_original_after_completion_is_ignored() {
        let data: Vec<u8> = vec![0x33; 2400];
        let dgs = fragments(3, true, &data, 0);
        let mut asm = VideoAssembler::new();
        for f in decode_all(&dgs) {
            asm.push_fragment(f);
        }
        // Re-deliver the last original (reordering, not a copy).
        let m = crate::media::decode(dgs.last().unwrap()).unwrap();
        asm.push_fragment(decode_fragment(m.payload).unwrap());
        assert_eq!(asm.duplicates_ignored, 1);
        assert_eq!(asm.frames_completed, 1);
        assert!(asm.pop_frame().is_some());
        assert!(asm.pop_frame().is_none());
    }

    #[test]
    fn a_new_epoch_keyframe_zero_resets_a_completed_stream() {
        // The original stream completes frame 5, then a server tier (or a
        // restarted share) starts again at 0. That keyframe must be
        // accepted, not mistaken for a straggler.
        let mut asm = VideoAssembler::new();
        for f in decode_all(&fragments(5, true, &[0x11; 1000], 0)) {
            asm.push_fragment(f);
        }
        assert_eq!(asm.frames_completed, 1);
        let fresh: Vec<u8> = vec![0x22; 1500];
        for f in decode_all(&fragments(0, true, &fresh, 0)) {
            asm.push_fragment(f);
        }
        assert_eq!(asm.frames_completed, 2);
        assert_eq!(asm.pop_frame().unwrap().data, vec![0x11; 1000]);
        assert_eq!(asm.pop_frame().unwrap().data, fresh);
    }

    #[test]
    fn oversized_fragment_count_is_rejected() {
        let payload = encode_fragment(0, 0, MAX_FRAME_FRAGMENTS + 1, true, false, &[0]);
        assert!(decode_fragment(&payload).is_err());
    }

    #[test]
    fn reorder_within_frame_tolerated() {
        let data: Vec<u8> = vec![0x55; 2400];
        let dgs = fragments(3, true, &data, 0);
        let mut frags = decode_all(&dgs);
        // Swap fragments 0 and 1 (network reorder).
        frags.swap(0, 1);
        let mut asm = VideoAssembler::new();
        for f in frags {
            asm.push_fragment(f);
        }
        let frame = asm.pop_frame().unwrap();
        assert_eq!(frame.data, data);
    }

    #[test]
    fn assembler_stats_start_zero() {
        let asm = VideoAssembler::new();
        assert_eq!(asm.frames_completed, 0);
        assert_eq!(asm.frames_dropped, 0);
        assert_eq!(asm.fragments_skipped, 0);
    }

    #[test]
    fn partial_frame_cleared_on_abort() {
        // Frame 0 (keyframe) starts but never completes; a delta for
        // frame 1 arrives: the partial frame's fragments must be
        // discarded, not left lingering.
        let key_part: Vec<u8> = vec![0x77; 2 * MAX_FRAGMENT_PAYLOAD + 100]; // 3 fragments
        let dgs = fragments(0, true, &key_part, 0);
        let mut frags = decode_all(&dgs);
        frags.retain(|f| f.frag_idx != 2); // drop the last: frame 0 incomplete

        let delta: Vec<u8> = vec![0x88; 500];
        let delta_dgs = fragments(1, false, &delta, 10);
        frags.extend(decode_all(&delta_dgs));

        let mut asm = VideoAssembler::new();
        for f in frags {
            asm.push_fragment(f);
        }

        assert_eq!(asm.frames_dropped, 1);
        assert!(asm.waiting_for_keyframe);
        assert!(asm.current.is_empty());
        assert!(asm.current_frame_id.is_none());
        assert!(asm.pop_frame().is_none());
    }

    #[test]
    fn gap_rate_counts_abort_and_cascade() {
        // key0 completes; frame1 assembles 2 of 3 fragments then aborts
        // (frame2 arrives mid-assembly); frames 2-5 are skipped while
        // waiting; key6 recovers. Window: 2 completed, 5 missed → 714‰.
        let key: Vec<u8> = vec![0x11; 1000];
        let big: Vec<u8> = vec![0x22; 2400]; // 3 fragments
        let small: Vec<u8> = vec![0x33; 500]; // 1 fragment

        let mut dgs = fragments(0, true, &key, 0);
        let f1 = fragments(1, false, &big, 5);
        dgs.extend([f1[0].clone(), f1[1].clone()]); // frag 2 lost → incomplete
        dgs.extend(fragments(2, false, &small, 10)); // aborts frame 1
        dgs.extend(fragments(3, false, &small, 12));
        dgs.extend(fragments(4, false, &small, 14));
        dgs.extend(fragments(5, false, &small, 16));
        dgs.extend(fragments(6, true, &key, 20)); // recovery keyframe

        let frags = decode_all(&dgs);
        let mut asm = VideoAssembler::new();
        for f in frags {
            asm.push_fragment(f);
        }

        assert_eq!(asm.frames_completed, 2);
        assert_eq!(asm.gap_rate_permille(), 714, "5 missed of 7 total frames");
        assert_eq!(asm.gap_rate_permille(), 0, "window resets on read");
    }

    #[test]
    fn gap_rate_zero_on_clean_stream() {
        let key: Vec<u8> = vec![0x11; 1000];
        let delta: Vec<u8> = vec![0x22; 900];
        let mut dgs = fragments(0, true, &key, 0);
        dgs.extend(fragments(1, false, &delta, 5));
        dgs.extend(fragments(2, false, &delta, 10));

        let frags = decode_all(&dgs);
        let mut asm = VideoAssembler::new();
        for f in frags {
            asm.push_fragment(f);
        }
        assert_eq!(asm.gap_rate_permille(), 0);
    }

    #[test]
    fn require_keyframe_drops_deltas_until_next_idr() {
        let mut asm = VideoAssembler::new();
        for f in decode_all(&fragments(0, true, &[0x11; 900], 0)) {
            asm.push_fragment(f);
        }
        assert_eq!(asm.pop_frame().unwrap().frame_id, 0);
        asm.require_keyframe();
        assert!(asm.needs_keyframe());
        for f in decode_all(&fragments(1, false, &[0x22; 500], 5)) {
            asm.push_fragment(f);
        }
        assert!(asm.pop_frame().is_none(), "delta after rebuild must wait");
        for f in decode_all(&fragments(2, true, &[0x33; 900], 10)) {
            asm.push_fragment(f);
        }
        assert_eq!(asm.pop_frame().unwrap().frame_id, 2);
        assert!(!asm.needs_keyframe());
    }

    #[test]
    fn keyframe_output_index_tracks_backlog() {
        let mut asm = VideoAssembler::new();
        assert_eq!(asm.output_len(), 0);
        assert_eq!(asm.last_keyframe_output_index(), None);
        for f in decode_all(&fragments(0, true, &[0x11; 1000], 0)) {
            asm.push_fragment(f);
        }
        for f in decode_all(&fragments(1, false, &[0x22; 900], 5)) {
            asm.push_fragment(f);
        }
        for f in decode_all(&fragments(2, true, &[0x33; 900], 10)) {
            asm.push_fragment(f);
        }
        assert_eq!(asm.output_len(), 3);
        assert_eq!(asm.last_keyframe_output_index(), Some(2));
        asm.note_missed_frame(1);
        // 3 completed + 1 externally noted missed → 250 permille.
        assert_eq!(asm.gap_rate_permille(), 250);
    }
}
