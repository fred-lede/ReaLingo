// The mixing layer: two 100 ms streams in, one stream out. Pure data — no cpal, no
// Tauri — so the balance rule and the leak gate can be tested with numbers.

// The tests describe chunks in samples; the module itself only counts them.
#[cfg(test)]
use crate::resample::chunk_samples;
use std::collections::VecDeque;

/// A 100 ms chunk is the unit everywhere in this module, the same quantum the capture
/// layer already emits (`chunk_samples(rate)` = rate / 10).
pub const CHUNK_MS: u64 = 100;
/// What each path is pulled towards. Speech sits well below full scale, so a whispered
/// microphone and a loud conference speaker end up at the same loudness for the model.
pub const TARGET_RMS: f32 = 0.08;
/// How far a path may be pulled in either direction — the same factor both ways, so a
/// boost and a cut are equally trusted. `GAIN_MAX` is what stops an idle channel from
/// being turned into a hiss; `GAIN_MIN` has to stay low enough that a far end already
/// playing at a third of full scale can still be brought to the target, which is the
/// whole point of balancing two paths.
pub const GAIN_MAX: f32 = 12.0;
pub const GAIN_MIN: f32 = 1.0 / GAIN_MAX;
/// Below this a path counts as silence, so it neither moves the gain nor wins a window.
pub const SILENCE_RMS: f32 = 0.002;
/// The microphone only counts as its own voice when it is this much louder than what
/// comes out of the speakers, which is what a leak back into the mic looks like.
pub const LEAK_MARGIN: f32 = 3.0;
/// How far one side may run ahead of the other before the missing side is padded with
/// silence instead of holding the output clock back.
pub const PAIR_AHEAD: usize = 5;
/// How far back the side timeline reaches. Long enough for a whole meeting turn plus the
/// voiceprint work that follows it, short enough that a long session does not grow it further.
pub const DEFAULT_CAP_SECONDS: u64 = 120;

/// Which capture a stretch of audio came from. `Near` is the microphone — the person in
/// front of the machine — `Far` is what the machine is playing, the other end of a call.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Near,
    Far,
}

/// The one place the label that reaches events and the frontend is written.
pub fn side_key(side: Side) -> &'static str {
    match side {
        Side::Near => "near",
        Side::Far => "far",
    }
}

/// One path's running loudness and the gain currently applied to it.
struct Balance {
    gain: f32,
}

impl Balance {
    fn new() -> Self {
        Self { gain: 1.0 }
    }

    /// Measure the chunk, move the gain towards the target, and return the scaled copy.
    /// The raw input is what the caller keeps for the diagnostic file; this is what the
    /// model hears.
    fn feed(&mut self, samples: &[i16]) -> Vec<i16> {
        let level = rms(samples);
        // Silence keeps the gain where it is: an idle channel must not be lifted into a
        // hiss, which is the difference between a helpful mixer and a noisy one.
        let target = if level < SILENCE_RMS {
            1.0
        } else {
            (TARGET_RMS / level).clamp(GAIN_MIN, GAIN_MAX)
        };
        // 0.2 per 100 ms chunk is the attack/release decision: about half a second to
        // settle, fast enough that the first words of a turn are not left behind.
        self.gain += (target - self.gain) * 0.2;
        samples
            .iter()
            .map(|&s| (s as f32 * self.gain).clamp(-32768.0, 32767.0) as i16)
            .collect()
    }
}

/// Loudest sample in a chunk, 0..1 - the number the input meter shows.
pub(crate) fn peak(samples: &[i16]) -> f32 {
    samples
        .iter()
        .map(|&s| (s as f32 / 32768.0).abs())
        .fold(0.0, f32::max)
}

/// Mean level of a chunk in 0..1, the unit every rule here is written in.
pub(crate) fn rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|&s| (s as f32 / 32768.0).powi(2)).sum::<f32>() / samples.len() as f32).sqrt()
}

/// One paired 100 ms of both captures.
pub struct MixedChunk {
    /// Position on the session's audio clock, the same basis as the VAD window offsets.
    pub start_ms: u64,
    /// What the model hears: the two balanced paths summed with saturation.
    pub mixed: Vec<i16>,
    /// Untouched, for the diagnostic stereo file.
    pub mic: Vec<i16>,
    pub sys: Vec<i16>,
    /// After the automatic gain, before the leak gate — what `Sides` compares and what
    /// a voiceprint is measured from.
    pub mic_balanced: Vec<i16>,
    pub sys_balanced: Vec<i16>,
}

/// Two capture streams in, one out. The capture layer hands over `rate / 10` samples at
/// a time, which is `CHUNK_MS`, so each push is one chunk; the clock counts emitted
/// chunks, so a stalled side cannot drag the output clock out of step with the audio.
pub struct Mixer {
    mic: Balance,
    sys: Balance,
    // (raw, balanced) per waiting chunk: the raw pair is what the stereo file needs.
    pending_mic: VecDeque<(Vec<i16>, Vec<i16>)>,
    pending_sys: VecDeque<(Vec<i16>, Vec<i16>)>,
    emitted: u64,
}

impl Mixer {
    pub fn new(_rate: u32) -> Self {
        Self {
            mic: Balance::new(),
            sys: Balance::new(),
            pending_mic: VecDeque::new(),
            pending_sys: VecDeque::new(),
            emitted: 0,
        }
    }

    /// The gains in use. Only the AGC tests look inside the mixer; the session reads level
    /// off the summed stream instead, which is what the model actually hears.
    #[cfg(test)]
    pub fn gains(&self) -> (f32, f32) {
        (self.mic.gain, self.sys.gain)
    }

    pub fn push_mic(&mut self, samples: &[i16]) -> Option<MixedChunk> {
        if samples.is_empty() {
            return None;
        }
        let balanced = self.mic.feed(samples);
        self.pending_mic.push_back((samples.to_vec(), balanced));
        self.pump()
    }

    pub fn push_sys(&mut self, samples: &[i16]) -> Option<MixedChunk> {
        if samples.is_empty() {
            return None;
        }
        let balanced = self.sys.feed(samples);
        self.pending_sys.push_back((samples.to_vec(), balanced));
        self.pump()
    }

    /// A pair is emitted when both sides have something for this slot; after
    /// `PAIR_AHEAD` chunks of nothing from the other side, the waiting audio goes out
    /// against silence. That window is the tolerance for one path's clock drifting or a
    /// device stopping: long enough to ride out a hiccup, short enough that a dead path
    /// does not add a second of latency to the live one.
    fn pump(&mut self) -> Option<MixedChunk> {
        // Both queues are tested before either is popped: taking one chunk out to look at
        // it would drop the other side's audio when the pair turns out to be incomplete.
        if !self.pending_mic.is_empty() && !self.pending_sys.is_empty() {
            let mic = self.pending_mic.pop_front().expect("checked above");
            let sys = self.pending_sys.pop_front().expect("checked above");
            return Some(self.emit(mic, sys));
        }
        if self.pending_sys.is_empty() && self.pending_mic.len() > PAIR_AHEAD {
            let mic = self.pending_mic.pop_front().expect("checked above");
            let len = mic.0.len();
            return Some(self.emit(mic, (vec![0; len], vec![0; len])));
        }
        if self.pending_mic.is_empty() && self.pending_sys.len() > PAIR_AHEAD {
            let sys = self.pending_sys.pop_front().expect("checked above");
            let len = sys.0.len();
            return Some(self.emit((vec![0; len], vec![0; len]), sys));
        }
        None
    }

    /// One chunk of output: the two balanced paths summed, the microphone left out when
    /// it is only carrying what the speakers are playing.
    fn emit(&mut self, mic: (Vec<i16>, Vec<i16>), sys: (Vec<i16>, Vec<i16>)) -> MixedChunk {
        let (mic_raw, mic_balanced) = mic;
        let (sys_raw, sys_balanced) = sys;
        let silence = vec![0i16; mic_balanced.len()];
        let added: &[i16] = if mic_carries_a_voice(rms(&mic_raw), rms(&sys_raw)) {
            &mic_balanced
        } else {
            &silence
        };
        let mixed = sum(added, &sys_balanced);
        self.emitted += 1;
        MixedChunk {
            start_ms: (self.emitted - 1) * CHUNK_MS,
            mixed,
            mic: mic_raw,
            sys: sys_raw,
            mic_balanced,
            sys_balanced,
        }
    }

    /// Anything still unpaired when a path stops, so the live side's last chunks are not
    /// swallowed by the one that went quiet.
    pub fn drain(&mut self) -> Vec<MixedChunk> {
        let mut out = Vec::new();
        while !self.pending_mic.is_empty() && !self.pending_sys.is_empty() {
            let mic = self.pending_mic.pop_front().expect("checked above");
            let sys = self.pending_sys.pop_front().expect("checked above");
            out.push(self.emit(mic, sys));
        }
        while let Some(mic) = self.pending_mic.pop_front() {
            let len = mic.0.len();
            out.push(self.emit(mic, (vec![0; len], vec![0; len])));
        }
        while let Some(sys) = self.pending_sys.pop_front() {
            let len = sys.0.len();
            out.push(self.emit((vec![0; len], vec![0; len]), sys));
        }
        out
    }
}

/// One stored 100 ms of both paths, on the session's audio clock.
struct SideChunk {
    start_ms: u64,
    mic: Vec<i16>,
    sys: Vec<i16>,
}

/// What was loud where. The mixer writes one entry per chunk; the speaker labeler reads a
/// VAD window back out of it, so a voiceprint is measured from the path that carried the
/// voice instead of the sum of both — the threshold was measured on single-source audio
/// and stays valid that way — and so a far-end voice leaking into the local microphone
/// cannot be labelled as a second person in the room.
///
/// Entries are `CHUNK_MS` long, the mixer's own chunk size, and the clock is audio time:
/// the same basis as the VAD window offsets and the cloud span fields.
pub struct Sides {
    chunks: VecDeque<SideChunk>,
    cap_chunks: usize,
}

/// A session's worth of empty timeline - the state a fresh session starts from.
impl Default for Sides {
    fn default() -> Self {
        Self::new(DEFAULT_CAP_SECONDS)
    }
}

impl Sides {
    /// Keeps `cap_seconds` of history: long enough for a turn that arrives after the
    /// audio that made it, short enough that a long meeting does not grow the heap.
    pub fn new(cap_seconds: u64) -> Self {
        Self { chunks: VecDeque::new(), cap_chunks: ((cap_seconds as usize * 1000) / CHUNK_MS as usize).max(1) }
    }

    pub fn push(&mut self, start_ms: u64, mic: &[i16], sys: &[i16]) {
        self.chunks.push_back(SideChunk { start_ms, mic: mic.to_vec(), sys: sys.to_vec() });
        while self.chunks.len() > self.cap_chunks {
            self.chunks.pop_front();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    /// The side that carried more of the audio in this window. Silence on both sides and
    /// an exact tie both mean "no side to point at" rather than a guess.
    pub fn side_of(&self, start_ms: u64, end_ms: u64) -> Option<Side> {
        let (mut mic, mut sys) = (0f32, 0f32);
        for chunk in self.covering(start_ms, end_ms) {
            mic += rms(&chunk.mic);
            sys += rms(&chunk.sys);
        }
        if mic == sys {
            return None;
        }
        Some(if mic > sys { Side::Near } else { Side::Far })
    }

    /// That side's stored audio for the window, which is what a voiceprint is built from.
    pub fn slice(&self, side: Side, start_ms: u64, end_ms: u64) -> Option<Vec<i16>> {
        let mut out = Vec::new();
        for chunk in self.covering(start_ms, end_ms) {
            out.extend(if side == Side::Near { &chunk.mic } else { &chunk.sys });
        }
        if out.is_empty() {
            None
        } else {
            Some(out)
        }
    }

    fn covering(&self, start_ms: u64, end_ms: u64) -> impl Iterator<Item = &SideChunk> {
        self.chunks
            .iter()
            .filter(move |chunk| chunk.start_ms < end_ms && chunk.start_ms + CHUNK_MS > start_ms)
    }
}

/// Whether the microphone is carrying a voice of its own or only what the speakers are
/// playing back. The leak signature is a microphone much *quieter* than the far end it
/// can hear; a local voice at a comparable level is not one, and the second clause is the
/// ordinary headphone case where there is nothing to leak.
fn mic_carries_a_voice(mic_rms: f32, sys_rms: f32) -> bool {
    mic_rms >= SILENCE_RMS && (sys_rms < SILENCE_RMS * 2.0 || mic_rms * LEAK_MARGIN >= sys_rms)
}

/// Two paths summed without wrapping: two voices at full scale must not cancel out.
fn sum(a: &[i16], b: &[i16]) -> Vec<i16> {
    a.iter()
        .zip(b.iter())
        .map(|(&x, &y)| (x as i32 + y as i32).clamp(-32768, 32767) as i16)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `rate` samples of a sine at `freq` Hz with the given amplitude (0..1).
    fn tone(amplitude: f32, rate: usize) -> Vec<i16> {
        (0..rate)
            .map(|i| {
                let value = amplitude * (2.0 * std::f32::consts::PI * 220.0 * i as f32 / rate as f32).sin();
                (value * 32767.0) as i16
            })
            .collect()
    }

    const RATE: u32 = 16_000;

    #[test]
    fn each_path_is_balanced_to_the_same_loudness() {
        let mut mixer = Mixer::new(RATE);
        // The loop closes on the settled output, not the first chunks: the gain moves a
        // fifth of the way per chunk, so the opening is still climbing by design.
        let mut mic_out: Vec<i16> = Vec::new();
        let mut sys_out: Vec<i16> = Vec::new();
        for _ in 0..20 {
            // A pair leaves on whichever push completes it, so collect from both.
            let a = mixer.push_mic(&tone(0.02, chunk_samples(RATE)));
            let b = mixer.push_sys(&tone(0.4, chunk_samples(RATE)));
            for chunk in [a, b].into_iter().flatten() {
                mic_out.extend_from_slice(&chunk.mic_balanced);
                sys_out.extend_from_slice(&chunk.sys_balanced);
            }
        }
        let tail = |all: &[i16]| rms(&all[all.len() - 5 * chunk_samples(RATE)..]);
        let (mic, sys) = (tail(&mic_out), tail(&sys_out));
        assert!(mic > TARGET_RMS * 0.65 && mic < TARGET_RMS * 1.35, "microphone landed at {mic}");
        assert!(sys > TARGET_RMS * 0.65 && sys < TARGET_RMS * 1.35, "system landed at {sys}");
        let (mic_gain, sys_gain) = mixer.gains();
        assert!(mic_gain > 1.0, "a quiet microphone should be lifted, got {mic_gain}");
        assert!(sys_gain < 1.0, "a loud system path should be pulled down, got {sys_gain}");
    }

    #[test]
    fn silence_is_not_amplified() {
        let mut mixer = Mixer::new(RATE);
        let quiet = vec![0i16; chunk_samples(RATE)];
        for _ in 0..20 {
            mixer.push_mic(&quiet);
            mixer.push_sys(&quiet);
        }
        let (mic_gain, sys_gain) = mixer.gains();
        assert_eq!(mic_gain, 1.0, "an idle microphone must stay as it is");
        assert_eq!(sys_gain, 1.0, "an idle system path must stay as it is");
        mixer.drain();
    }

    /// Both paths pushed together, returning everything the mixer emitted.
    fn feed_both(mixer: &mut Mixer, mic: &[i16], sys: &[i16]) -> Vec<MixedChunk> {
        let a = mixer.push_mic(mic);
        let b = mixer.push_sys(sys);
        [a, b].into_iter().flatten().collect()
    }

    #[test]
    fn the_microphone_path_is_gated_when_the_speaker_is_bleeding_back() {
        let mut mixer = Mixer::new(RATE);
        // A conference speaker loud enough that the microphone hears it: the mic carries
        // the same talker at a fifth of the level, which is a leak, not a second voice.
        let loud = tone(0.4, chunk_samples(RATE));
        let leak = tone(0.07, chunk_samples(RATE));
        for _ in 0..20 {
            let out = feed_both(&mut mixer, &leak, &loud);
            for chunk in out {
                let moved = chunk
                    .mixed
                    .iter()
                    .zip(chunk.sys_balanced.iter())
                    .map(|(&a, &b)| (a - b).abs().max(0) as i32)
                    .max()
                    .unwrap_or(0);
                assert!(
                    moved <= 2,
                    "a leaked microphone path was added to the output: {moved} LSB apart"
                );
            }
        }
        // The same microphone with a voice of its own is not gated.
        let mut own = Mixer::new(RATE);
        for _ in 0..20 {
            let out = feed_both(&mut own, &tone(0.35, chunk_samples(RATE)), &loud);
            if let Some(chunk) = out.last() {
                let moved = chunk
                    .mixed
                    .iter()
                    .zip(chunk.sys_balanced.iter())
                    .map(|(&a, &b)| (a - b).abs())
                    .max()
                    .unwrap_or(0);
                assert!(moved > 200, "a real local voice was gated away: {moved}");
            }
        }
    }

    #[test]
    fn headphones_change_nothing() {
        // Both paths at a similar level is the headphone case: nothing is bleeding, so
        // both are added and the sum is the sum.
        let mut mixer = Mixer::new(RATE);
        for _ in 0..20 {
            let out = feed_both(&mut mixer, &tone(0.1, chunk_samples(RATE)), &tone(0.1, chunk_samples(RATE)));
            for chunk in out {
                let summed = chunk
                    .mic_balanced
                    .iter()
                    .zip(chunk.sys_balanced.iter())
                    .map(|(&a, &b)| (a as i32 + b as i32).clamp(-32768, 32767) as i16);
                assert_eq!(chunk.mixed, summed.collect::<Vec<i16>>(), "both paths should be in the mix");
            }
        }
    }

    #[test]
    fn summing_two_paths_does_not_wrap_around() {
        let loud = vec![i16::MAX; chunk_samples(RATE)];
        let mixed = sum(&loud, &loud);
        assert!(mixed.iter().all(|&s| s == i16::MAX), "two full-scale paths cancelled to {}", mixed[0]);
        let quiet = vec![i16::MIN; 8];
        assert!(sum(&quiet, &quiet).iter().all(|&s| s == i16::MIN));
    }

    #[test]
    fn a_pair_is_emitted_only_when_both_sides_have_a_chunk() {
        let mut mixer = Mixer::new(RATE);
        let quiet = vec![0i16; chunk_samples(RATE)];
        assert!(mixer.push_mic(&quiet).is_none(), "one side alone must not advance the clock");
        let first = mixer.push_sys(&quiet).expect("the pair that both sides have");
        assert_eq!(first.start_ms, 0);
        assert!(mixer.push_mic(&quiet).is_none());
        assert_eq!(mixer.push_sys(&quiet).expect("second pair").start_ms, CHUNK_MS);
    }

    #[test]
    fn a_long_gap_on_one_side_is_padded_not_stalled() {
        let mut mixer = Mixer::new(RATE);
        let quiet = vec![0i16; chunk_samples(RATE)];
        let mut emitted = Vec::new();
        for _ in 0..8 {
            emitted.extend(feed_both(&mut mixer, &quiet, &[]));
        }
        assert!(!emitted.is_empty(), "a microphone alone should still reach the model after the tolerance window");
        let last = emitted.last().expect("a padded chunk");
        assert!(last.sys.iter().all(|&s| s == 0), "the missing side is silence, not stale audio");
        assert_eq!(last.sys.len(), last.mic.len(), "the padding is the same length as the real side");
    }

    #[test]
    fn drain_returns_what_is_left_when_a_path_stops() {
        let mut mixer = Mixer::new(RATE);
        let quiet = vec![0i16; chunk_samples(RATE)];
        mixer.push_mic(&quiet);
        mixer.push_sys(&quiet);
        mixer.push_mic(&quiet);
        mixer.push_sys(&quiet);
        mixer.push_mic(&quiet);
        let left = mixer.drain();
        assert_eq!(left.len(), 1, "the third microphone chunk was never paired");
        assert_eq!(left[0].start_ms, 2 * CHUNK_MS, "the leftover keeps its place on the clock");
        assert!(left[0].sys.iter().all(|&s| s == 0));
    }

    #[test]
    fn gain_saturates_at_the_limits() {
        let mut mixer = Mixer::new(RATE);
        for _ in 0..40 {
            mixer.push_mic(&tone(0.001, chunk_samples(RATE)));
            mixer.push_sys(&tone(0.6, chunk_samples(RATE)));
        }
        let (mic_gain, sys_gain) = mixer.gains();
        assert!(mic_gain <= GAIN_MAX, "a near-silent path was boosted to {mic_gain}");
        assert!(sys_gain >= GAIN_MIN, "a loud path was squashed to {sys_gain}");
    }

    #[test]
    fn the_side_with_more_energy_in_the_window_wins() {
        let mut sides = Sides::new(120);
        for i in 0..10 {
            sides.push(i * CHUNK_MS, &tone(0.3, chunk_samples(RATE)), &tone(0.01, chunk_samples(RATE)));
        }
        for i in 0..10 {
            sides.push(1000 + i * CHUNK_MS, &tone(0.01, chunk_samples(RATE)), &tone(0.3, chunk_samples(RATE)));
        }
        assert_eq!(sides.side_of(0, 1000), Some(Side::Near), "the first second is the local voice");
        assert_eq!(sides.side_of(1000, 2000), Some(Side::Far), "the second second is the far end");
    }

    #[test]
    fn a_window_with_no_energy_in_either_side_has_no_winner() {
        let mut sides = Sides::new(120);
        let quiet = vec![0i16; chunk_samples(RATE)];
        for i in 0..10 {
            sides.push(i * CHUNK_MS, &quiet, &quiet);
        }
        assert_eq!(sides.side_of(0, 1000), None, "silence on both sides names no side");
        // Exactly as loud on both sides is the both-talking-at-once case: pointing at one
        // of them would be a guess.
        let mut both = Sides::new(120);
        for i in 0..10 {
            both.push(i * CHUNK_MS, &tone(0.2, chunk_samples(RATE)), &tone(0.2, chunk_samples(RATE)));
        }
        assert_eq!(both.side_of(0, 1000), None, "an exact tie is not a winner");
    }

    #[test]
    fn a_slice_returns_the_asked_side_of_the_stored_audio() {
        let mut sides = Sides::new(120);
        let mic = tone(0.3, chunk_samples(RATE));
        let sys = tone(0.05, chunk_samples(RATE));
        sides.push(0, &mic, &sys);
        sides.push(CHUNK_MS, &mic, &sys);
        let near = sides.slice(Side::Near, 0, 200).expect("the near side of that window");
        assert_eq!(near, [mic.clone(), mic].concat(), "the voiceprint comes from the stored path, not the mix");
        assert_eq!(sides.slice(Side::Far, 500, 600), None, "nothing was stored for that window");
    }

    #[test]
    fn the_timeline_drops_what_is_older_than_its_cap() {
        let mut sides = Sides::new(1);
        for i in 0..30 {
            sides.push(i * CHUNK_MS, &tone(0.3, chunk_samples(RATE)), &tone(0.02, chunk_samples(RATE)));
        }
        assert_eq!(sides.side_of(0, 100), None, "a second ago is all this timeline keeps");
        assert_eq!(sides.side_of(2000, 2900), Some(Side::Near), "the recent window is still there");
    }
}
