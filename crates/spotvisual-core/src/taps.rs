//! Tap to sync: the user taps along with the singing to time every word.
//! Only times are kept, never the lyrics themselves.

use crate::lyrics::{TimedLine, TimingAccuracy};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A tap this long before a line belongs to nothing.
const EARLY_MS: u64 = 1_500;
/// Once the next line has run for this long, the current one is given up.
const LATE_MS: u64 = 500;
/// Shortest line a tapped line can leave behind.
const MIN_LINE_MS: u64 = 50;

/// Tapped word starts of one track, by line number.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Taps {
    /// Fingerprint of the lyrics the taps belong to.
    pub source: String,
    pub lines: BTreeMap<u32, Vec<u64>>,
}

impl Taps {
    /// `lines` with the tapped times. Entries that do not fit are ignored.
    pub fn apply(&self, lines: &[TimedLine]) -> Vec<TimedLine> {
        let mut out = lines.to_vec();
        for (&i, starts) in &self.lines {
            let i = i as usize;
            let floor = i.checked_sub(1).and_then(|p| out.get(p)).map_or(0, |p| {
                p.words.last().map_or(p.start_ms, |w| w.start_ms) + MIN_LINE_MS
            });
            let next = lines.get(i + 1).map(|n| (n.start_ms, n.end_ms));
            let Some(line) = out.get_mut(i) else { continue };
            let fits = starts.len() == line.words.len()
                && starts.windows(2).all(|w| w[0] <= w[1])
                && starts.first().is_some_and(|s| *s >= floor);
            let Some(&last) = starts
                .last()
                .filter(|l| fits && next.is_none_or(|n| **l + 2 * MIN_LINE_MS < n.1))
            else {
                continue;
            };
            // Leave the last word some time, but not beyond the next line.
            let end = line.end_ms.max(last + 400);
            let end = next.map_or(end, |n| end.min(n.0.max(last + MIN_LINE_MS)));
            line.start_ms = starts[0];
            line.end_ms = end;
            for (k, w) in line.words.iter_mut().enumerate() {
                w.start_ms = starts[k];
                w.end_ms = starts.get(k + 1).copied().unwrap_or(end);
                w.accuracy = TimingAccuracy::Exact;
            }
            let start = starts[0];
            // A line sung past the start of the next one pushes it back.
            if let Some(n) = out.get_mut(i + 1).filter(|n| n.start_ms < end) {
                n.start_ms = end;
                for w in &mut n.words {
                    w.start_ms = w.start_ms.max(end);
                    w.end_ms = w.end_ms.max(end);
                }
            }
            if let Some(p) = i.checked_sub(1).and_then(|p| out.get_mut(p)) {
                p.end_ms = p.end_ms.min(start);
                for w in &mut p.words {
                    w.end_ms = w.end_ms.min(start);
                }
            }
        }
        out
    }
}

/// A tapping session: which word is next.
#[derive(Debug, Clone)]
pub struct Tapper {
    pub line: usize,
    /// Next word to tap in `line`.
    pub word: usize,
    current: Vec<u64>,
    pub taps: Taps,
}

/// Line to continue with at `pos`: the running one if it just began.
fn line_at(lines: &[TimedLine], pos: u64) -> usize {
    lines
        .partition_point(|l| l.start_ms + LATE_MS < pos)
        .min(lines.len().saturating_sub(1))
}

impl Tapper {
    /// Start at `pos`, keeping earlier `taps` of the same lyrics.
    pub fn new(lines: &[TimedLine], pos: u64, taps: Taps) -> Self {
        Self {
            line: line_at(lines, pos),
            word: 0,
            current: Vec::new(),
            taps,
        }
    }

    /// The playback position jumped, or the user wants to repeat the line.
    pub fn restart(&mut self, lines: &[TimedLine], pos: u64) {
        self.line = line_at(lines, pos);
        self.word = 0;
        self.current.clear();
    }

    /// The next word is sung at `pos`.
    pub fn tap(&mut self, lines: &[TimedLine], pos: u64) {
        if lines
            .get(self.line + 1)
            .is_some_and(|n| pos > n.start_ms + LATE_MS)
        {
            self.restart(lines, pos); // missed words: go on with the current line
        }
        let Some(line) = lines.get(self.line) else {
            return;
        };
        let too_early = self.word == 0 && pos + EARLY_MS < line.start_ms;
        let backwards = self.current.last().is_some_and(|l| pos < *l);
        if too_early || backwards {
            return;
        }
        self.current.push(pos);
        self.word += 1;
        if self.word == line.words.len() {
            let done = std::mem::take(&mut self.current);
            self.taps.lines.insert(self.line as u32, done);
            self.line += 1;
            self.word = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::parse_lrc;

    fn lines() -> Vec<TimedLine> {
        let src = "[00:02.00]one two three\n[00:05.00]four five\n[00:08.00]six\n";
        parse_lrc(src, Some(20_000)).unwrap().0.lines
    }

    #[test]
    fn taps_time_each_word() {
        let l = lines();
        let mut t = Tapper::new(&l, 0, Taps::default());
        t.tap(&l, 100); // far too early
        assert_eq!((t.line, t.word), (0, 0));
        for p in [1_900, 2_600, 3_100, 5_100, 6_000] {
            t.tap(&l, p);
        }
        assert_eq!((t.line, t.word), (2, 0));
        let timed = t.taps.apply(&l);
        let starts = |i: usize| {
            timed[i]
                .words
                .iter()
                .map(|w| w.start_ms)
                .collect::<Vec<_>>()
        };
        assert_eq!(starts(0), [1_900, 2_600, 3_100]);
        assert_eq!(starts(1), [5_100, 6_000]);
        assert_eq!(timed[0].start_ms, 1_900);
        assert_eq!(timed[2], l[2], "not tapped: unchanged");
        assert!(
            timed[0]
                .words
                .iter()
                .all(|w| w.accuracy == TimingAccuracy::Exact)
        );
        // Late last word: the next line waits for it.
        let late = Taps {
            lines: BTreeMap::from([(0, vec![2_000, 3_000, 5_300])]),
            ..Default::default()
        };
        let late = late.apply(&l);
        assert_eq!((late[0].end_ms, late[1].start_ms), (5_350, 5_350));
        // Saved and loaded: the same.
        let json = serde_json::to_string(&t.taps).unwrap();
        assert_eq!(serde_json::from_str::<Taps>(&json).unwrap(), t.taps);
    }

    #[test]
    fn missed_words_and_jumps_do_not_shift_later_lines() {
        let l = lines();
        let mut t = Tapper::new(&l, 0, Taps::default());
        t.tap(&l, 2_000);
        t.tap(&l, 5_600); // the singer is already in line two
        assert_eq!((t.line, t.word), (2, 0), "too late to start line two");
        t.restart(&l, 5_000);
        assert_eq!(t.line, 1);
        t.tap(&l, 5_050);
        t.tap(&l, 5_500);
        assert_eq!(t.taps.lines.keys().copied().collect::<Vec<_>>(), [1]);
        // Past the end: harmless.
        t.restart(&l, 19_000);
        t.tap(&l, 19_000);
        t.tap(&l, 19_100);
    }

    #[test]
    fn bad_taps_are_ignored() {
        let l = lines();
        for starts in [vec![], vec![1], vec![3_000, 2_000], vec![100, 200]] {
            let taps = Taps {
                source: String::new(),
                lines: BTreeMap::from([(1, starts), (99, vec![1])]),
            };
            assert_eq!(taps.apply(&l), l);
        }
    }
}
