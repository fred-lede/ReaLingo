//! Attaching a locally-heard voice to a line the server sent back.
//!
//! In cloud mode the server decides where a sentence begins and ends, and the app decides
//! who was speaking. The two decisions are on the same audio clock but rarely agree to the
//! millisecond: the server cuts on its own VAD, the local engine on a window boundary. This
//! module is the join — overlap first, near-miss second, nothing otherwise.

/// One voice the local engine recognised, placed on the session's audio clock.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeakerLabel {
    pub start_ms: u64,
    pub end_ms: u64,
    pub label: String,
    /// The id this window was stored under in `SegmentTable`, so a line that takes this
    /// label can also be clicked to name or re-name the voice behind it. 0 when the window
    /// was too old to keep.
    pub segment_id: u64,
    /// Which capture path this window came from - `"near"` for the microphone, `"far"` for the
    /// machine's own output. `None` when the session has one path or the window cannot be
    /// attributed. A server sentence that takes this label takes the mark with it.
    pub side: Option<String>,
}

/// The label whose window overlaps the line the most, or the nearest one when the line falls
/// just outside every window. A server sentence that starts a moment before or after a
/// labelled window still names the same person, so a small gap is worth bridging; a large one
/// means we would be guessing, and an unnamed line is honest.
pub fn label_for<'a>(
    labels: &'a [SpeakerLabel],
    start_ms: u64,
    end_ms: u64,
    tolerance_ms: u64,
) -> Option<&'a str> {
    pick(labels, start_ms, end_ms, tolerance_ms).map(|found| found.label.as_str())
}

/// The whole winning label, for a caller that also wants the segment it came from.
pub fn pick<'a>(
    labels: &'a [SpeakerLabel],
    start_ms: u64,
    end_ms: u64,
    tolerance_ms: u64,
) -> Option<&'a SpeakerLabel> {
    let (start, end) = (start_ms.min(end_ms), start_ms.max(end_ms));
    let mut best: Option<(u64, &'a SpeakerLabel)> = None;
    let mut near: Option<(u64, &'a SpeakerLabel)> = None;
    for item in labels {
        let overlap = end.min(item.end_ms).saturating_sub(start.max(item.start_ms));
        if overlap > 0 {
            if best.as_ref().is_none_or(|(held, _)| overlap > *held) {
                best = Some((overlap, item));
            }
            continue;
        }
        // Gap between the two ranges: how far the nearer edge of each sits from the other.
        let gap = item.start_ms.saturating_sub(end).max(start.saturating_sub(item.end_ms));
        if gap <= tolerance_ms && near.as_ref().is_none_or(|(held, _)| gap < *held) {
            near = Some((gap, item));
        }
    }
    best.or(near).map(|(_, item)| item)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(start_ms: u64, end_ms: u64, who: &str) -> SpeakerLabel {
        SpeakerLabel { start_ms, end_ms, label: who.into(), segment_id: 0, side: None }
    }

    #[test]
    fn a_line_takes_the_label_with_the_most_overlap() {
        let labels = [label(0, 4_000, "講者 1"), label(3_000, 5_000, "王總")];
        assert_eq!(label_for(&labels, 3_200, 4_800, 800), Some("王總"));
        assert_eq!(label_for(&labels, 500, 2_000, 800), Some("講者 1"));
    }

    #[test]
    fn a_line_800ms_away_still_gets_a_name_but_900ms_does_not() {
        let labels = [label(0, 1_000, "王總")];
        assert_eq!(label_for(&labels, 1_600, 2_600, 800), Some("王總"));
        assert_eq!(label_for(&labels, 1_900, 2_900, 800), None);
    }

    /// A caller that needs the audio, not just the name, gets the whole label.
    #[test]
    fn the_winner_can_be_taken_whole_with_its_segment() {
        let labels = [SpeakerLabel { start_ms: 0, end_ms: 1_000, label: "王總".into(), segment_id: 7, side: None }];
        let found = pick(&labels, 900, 1_400, 800).unwrap();
        assert_eq!(found.label, "王總");
        assert_eq!(found.segment_id, 7);
    }

    #[test]
    fn an_unmatched_line_stays_unnamed() {
        let labels = [label(0, 1_000, "王總")];
        assert_eq!(label_for(&labels, 30_000, 32_000, 800), None);
        assert_eq!(label_for(&[], 0, 1_000, 800), None);
    }

    /// A server sentence can arrive with its times the wrong way round; that must not turn a
    /// real overlap into a gap.
    #[test]
    fn a_line_given_end_before_start_still_matches() {
        let labels = [label(1_000, 2_000, "王總")];
        assert_eq!(label_for(&labels, 1_500, 1_200, 800), Some("王總"));
    }
}
