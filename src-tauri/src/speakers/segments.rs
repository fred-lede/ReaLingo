//! The few labelled windows the app can still act on.
//!
//! A label on screen is only useful if the audio behind it can still be
//! reached: assigning a name to a speaker, or cropping that stretch into a
//! voice sample, both need the samples, not just the text. Keeping every window
//! of a long session would grow without bound (480 kB per minute of speech), so
//! the table holds the newest stretch of the session and lets the rest go.
//!
//! Ids are 1-based and monotonic for the life of the table, and never reused:
//! the frontend holds them in `Line.speakerSegment`, and a reused id would let a
//! click name the wrong stretch of audio.

use std::collections::VecDeque;

/// One labelled stretch of the session, with the audio that produced it.
#[derive(Debug, Clone)]
pub struct SpeakerSegment {
    pub id: u64,
    pub label: String,
    /// The label this segment arrived with — `講者 2` before anyone is named. Kept so a
    /// hand-made assignment can be undone without guessing what the anonymous label was.
    pub anon: String,
    /// Both times are on the session's audio clock — samples sent since the
    /// session started — not the wall clock. They are only ever compared with
    /// each other, because a model pause moves the wall clock without moving
    /// the audio.
    pub start_ms: u64,
    pub end_ms: u64,
    pub samples: Vec<f32>,
}

/// The newest segments of one session, bounded by count and by age.
pub struct SegmentTable {
    segments: VecDeque<SpeakerSegment>,
    max_segments: usize,
    max_age_ms: u64,
    next_id: u64,
}

impl Default for SegmentTable {
    /// The production bounds: a couple of minutes of windows, enough that the name on a line
    /// that just scrolled past can still be clicked.
    fn default() -> Self {
        Self::new(50, 120_000)
    }
}

impl SegmentTable {
    pub fn new(max_segments: usize, max_age_ms: u64) -> Self {
        Self { segments: VecDeque::new(), max_segments, max_age_ms, next_id: 1 }
    }

    /// Add one segment and return the id it was given.
    ///
    /// `now_ms` is the session's audio position — the end of the newest window,
    /// on the same clock as `start_ms`/`end_ms` — never the wall clock. A window
    /// that arrives far behind that position (a late or replayed one) is given an
    /// id but not kept: it is already too old for the user to be pointing at.
    pub fn push(
        &mut self,
        label: &str,
        start_ms: u64,
        end_ms: u64,
        samples: Vec<f32>,
        now_ms: u64,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        if now_ms.saturating_sub(end_ms) > self.max_age_ms {
            return id;
        }
        self.segments.push_back(SpeakerSegment {
            id,
            label: label.into(),
            anon: label.into(),
            start_ms,
            end_ms,
            samples,
        });
        while self.segments.len() > self.max_segments {
            self.segments.pop_front();
        }
        id
    }

    pub fn get(&self, id: u64) -> Option<&SpeakerSegment> {
        self.segments.iter().find(|segment| segment.id == id)
    }

    pub fn label_of(&self, id: u64) -> Option<String> {
        self.get(id).map(|segment| segment.label.clone())
    }

    /// Every kept segment currently shown under this label — the segments a
    /// rename has to move along with it.
    pub fn ids_with_label(&self, label: &str) -> Vec<u64> {
        self.segments
            .iter()
            .filter(|segment| segment.label == label)
            .map(|segment| segment.id)
            .collect()
    }

    /// Point every segment of one anonymous label at a real name. Returns how
    /// many moved, so the caller can say what the user just did.
    pub fn relabel(&mut self, from: &str, to: &str) -> usize {
        let mut moved = 0;
        for segment in self.segments.iter_mut() {
            if segment.label == from {
                segment.label = to.to_owned();
                moved += 1;
            }
        }
        moved
    }

    /// Put every segment currently shown as `name` back to the anonymous label it was born
    /// with, and report which ids moved.
    pub fn revert(&mut self, name: &str) -> Vec<u64> {
        let mut moved = Vec::new();
        for segment in self.segments.iter_mut() {
            if segment.label == name {
                segment.label = segment.anon.clone();
                moved.push(segment.id);
            }
        }
        moved
    }

    pub fn len(&self) -> usize {
        self.segments.len()
    }

    /// True when nothing is kept. Kept because `len` is public: the pair is what
    /// a reader wants, and an empty table is the normal state when the feature
    /// is off.
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }
}

/// Collapse samples into `buckets` peaks for a waveform: the loudest |sample| in each slice.
/// A picker only needs to show where speech is, so this is deliberately the loud end of each
/// slice rather than its average — an average of a short consonant vanishes.
pub fn peak_levels(samples: &[f32], buckets: usize) -> Vec<f32> {
    if samples.is_empty() || buckets == 0 {
        return vec![];
    }
    let step = samples.len().div_ceil(buckets);
    samples
        .chunks(step)
        .map(|slice| {
            slice
                .iter()
                .fold(0.0f32, |loudest, s| loudest.max(s.abs()))
                .min(1.0)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::SegmentTable;

    #[test]
    fn the_table_keeps_only_the_newest_segments() {
        let mut t = SegmentTable::new(3, 120_000);
        for i in 0..5 {
            t.push("講者 1", i * 1000, i * 1000 + 900, vec![0.1; 8], i * 1000);
        }
        assert_eq!(t.len(), 3);
        assert!(t.get(1).is_none() && t.get(5).is_some());
    }

    #[test]
    fn a_segment_older_than_the_window_is_dropped_when_it_arrives() {
        let mut t = SegmentTable::new(50, 1_000);
        t.push("講者 1", 0, 400, vec![0.1; 8], 9_000);
        assert_eq!(t.len(), 0);
    }

    #[test]
    fn relabel_renames_every_segment_of_that_speaker() {
        let mut t = SegmentTable::new(50, 120_000);
        t.push("講者 2", 0, 900, vec![0.1; 8], 900);
        t.push("講者 1", 1000, 1900, vec![0.2; 8], 1900);
        t.push("講者 2", 2000, 2900, vec![0.3; 8], 2900);
        assert_eq!(t.relabel("講者 2", "王總"), 2);
        assert_eq!(t.label_of(t.ids_with_label("王總")[0]).as_deref(), Some("王總"));
    }

    /// Reverting must find the anonymous label each segment was born with, not guess it.
    #[test]
    fn a_revert_puts_a_name_back_to_the_label_it_was_given() {
        let mut table = SegmentTable::new(50, 120_000);
        let first = table.push("講者 1", 0, 1_000, vec![0.1; 10], 1_000);
        let second = table.push("講者 1", 1_000, 2_000, vec![0.2; 10], 2_000);
        let other = table.push("講者 2", 2_000, 3_000, vec![0.3; 10], 3_000);

        table.relabel("講者 1", "王總");
        assert_eq!(table.label_of(first).as_deref(), Some("王總"));

        let back = table.revert("王總");
        assert_eq!(back, vec![first, second]);
        assert_eq!(table.label_of(first).as_deref(), Some("講者 1"));
        assert_eq!(table.label_of(second).as_deref(), Some("講者 1"));
        // The other speaker is untouched.
        assert_eq!(table.label_of(other).as_deref(), Some("講者 2"));
    }

    #[test]
    fn ids_are_never_reused_even_after_the_oldest_is_dropped() {
        let mut t = SegmentTable::new(2, 120_000);
        t.push("講者 1", 0, 900, vec![0.1; 8], 900);
        t.push("講者 1", 1000, 1900, vec![0.1; 8], 1900);
        let third = t.push("講者 1", 2000, 2900, vec![0.1; 8], 2900);
        assert_eq!(third, 3);
        assert!(t.get(1).is_none(), "the oldest segment left the table");
        assert_eq!(t.label_of(3).as_deref(), Some("講者 1"));
    }
}
