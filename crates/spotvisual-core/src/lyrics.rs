//! Timed lyrics model plus importers for LRC (standard + enhanced word tags) and
//! the SpotVisual word-level JSON format.

use crate::hash::fingerprint;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use unicode_segmentation::UnicodeSegmentation;

/// Minimum duration for an estimated word when the line is long enough.
const MIN_WORD_MS: u64 = 120;
/// Used when the last line has no following timestamp and no known duration.
const DEFAULT_LAST_LINE_MS: u64 = 5_000;
/// Hard bounds so hostile files cannot blow up memory or the renderer.
pub const MAX_LINES: usize = 4_000;
pub const MAX_WORDS_PER_LINE: usize = 64;
pub const MAX_LINE_CHARS: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingAccuracy {
    Exact,
    Estimated,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimedWord {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    pub accuracy: TimingAccuracy,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimedLine {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    pub words: Vec<TimedWord>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimedLyrics {
    pub lines: Vec<TimedLine>,
    /// True for tracks known to have no vocals: never generate fake lyrics.
    pub instrumental: bool,
    /// Stable fingerprint of the source document.
    pub fingerprint: String,
    /// Human-readable source format, e.g. "lrc", "json".
    pub format: String,
}

impl TimedLyrics {
    pub fn instrumental(fingerprint: String) -> Self {
        Self {
            lines: Vec::new(),
            instrumental: true,
            fingerprint,
            format: "instrumental".into(),
        }
    }
    pub fn has_estimated_words(&self) -> bool {
        self.lines
            .iter()
            .flat_map(|l| &l.words)
            .any(|w| w.accuracy != TimingAccuracy::Exact)
    }
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum LyricsError {
    #[error("no lyrics available")]
    NotFound,
    #[error("lyrics unsupported: {0}")]
    Unsupported(String),
    #[error("lyrics parse error: {0}")]
    Parse(String),
    #[error("lyrics provider not authorized: {0}")]
    Unauthorized(String),
    #[error("lyrics provider rate limited")]
    RateLimited { retry_after_ms: Option<u64> },
    #[error("temporary lyrics provider failure: {0}")]
    Transient(String),
}

impl LyricsError {
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            LyricsError::RateLimited { .. } | LyricsError::Transient(_)
        )
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParseReport {
    pub malformed_lines: usize,
    pub merged_equal_timestamps: usize,
}

/// Parse `mm:ss`, `mm:ss.xx`, `mm:ss.xxx` or `mm:ss:xx` into milliseconds.
fn parse_timestamp(tag: &str) -> Option<u64> {
    let (min, rest) = tag.split_once(':')?;
    let (sec, frac) = match rest.find(['.', ':']) {
        Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        None => (rest, None),
    };
    if min.is_empty() || !min.bytes().all(|b| b.is_ascii_digit()) || min.len() > 4 {
        return None;
    }
    if sec.len() != 2 || !sec.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let min: u64 = min.parse().ok()?;
    let sec: u64 = sec.parse().ok()?;
    if sec >= 60 {
        return None;
    }
    let frac_ms = match frac {
        None => 0,
        Some(f) if !f.is_empty() && f.len() <= 3 && f.bytes().all(|b| b.is_ascii_digit()) => {
            let v: u64 = f.parse().ok()?;
            v * 10u64.pow(3 - f.len() as u32)
        }
        Some(_) => return None,
    };
    Some(min * 60_000 + sec * 1_000 + frac_ms)
}

struct RawEntry {
    time: i64,
    order: usize,
    text: String,
    /// Enhanced LRC word tags: (time, word text).
    words: Vec<(i64, String)>,
}

/// Split enhanced-LRC text like `<00:01.00>City <00:01.40>lights` into words.
/// Returns plain text and (possibly empty) word tags.
fn split_enhanced(text: &str) -> Option<(String, Vec<(i64, String)>)> {
    if !text.contains('<') {
        return Some((text.trim().to_string(), Vec::new()));
    }
    let mut words = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    let mut current: Option<i64> = None;
    loop {
        let (before, after) = match rest.find('<') {
            Some(i) => (&rest[..i], Some(&rest[i + 1..])),
            None => (rest, None),
        };
        for w in before.split_whitespace() {
            // Words before the first tag inherit the line start (marked by -1).
            words.push((current.unwrap_or(-1), w.to_string()));
            if !plain.is_empty() {
                plain.push(' ');
            }
            plain.push_str(w);
        }
        let Some(after) = after else { break };
        let close = after.find('>')?;
        current = Some(parse_timestamp(&after[..close])? as i64);
        rest = &after[close + 1..];
    }
    Some((plain, words))
}

pub fn parse_lrc(
    src: &str,
    duration_ms: Option<u64>,
) -> Result<(TimedLyrics, ParseReport), LyricsError> {
    let mut report = ParseReport::default();
    let mut offset_ms: i64 = 0;
    let mut entries: Vec<RawEntry> = Vec::new();
    let mut saw_timestamp = false;

    for raw in src.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if !line.starts_with('[') {
            report.malformed_lines += 1;
            continue;
        }
        let mut rest = line;
        let mut times = Vec::new();
        let mut bad = false;
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(close) = stripped.find(']') else {
                bad = true;
                break;
            };
            let tag = &stripped[..close];
            if let Some(t) = parse_timestamp(tag) {
                times.push(t as i64);
            } else if times.is_empty() {
                // Metadata tag, e.g. [ar:...] or [offset:+250]; must stand alone.
                if !stripped[close + 1..].trim().is_empty() {
                    bad = true;
                    break;
                }
                match tag.split_once(':') {
                    Some((k, v)) if k.trim().eq_ignore_ascii_case("offset") => {
                        match v.trim().parse::<i64>() {
                            Ok(o) => offset_ms = o.clamp(-600_000, 600_000),
                            Err(_) => report.malformed_lines += 1,
                        }
                    }
                    Some((k, _)) if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphabetic()) => {
                    }
                    _ => bad = true,
                }
                rest = "";
                break;
            } else {
                // Text that happens to start with '[' after timestamps.
                break;
            }
            rest = &stripped[close + 1..];
        }
        if bad {
            report.malformed_lines += 1;
            continue;
        }
        if times.is_empty() {
            continue;
        }
        saw_timestamp = true;
        let Some((text, words)) = split_enhanced(rest) else {
            report.malformed_lines += 1;
            continue;
        };
        if text.chars().count() > MAX_LINE_CHARS {
            report.malformed_lines += 1;
            continue;
        }
        for t in times {
            let order = entries.len();
            entries.push(RawEntry {
                time: t,
                order,
                text: text.clone(),
                words: words.clone(),
            });
        }
        if entries.len() > MAX_LINES {
            return Err(LyricsError::Parse(format!(
                "more than {MAX_LINES} timed lines"
            )));
        }
    }
    if !saw_timestamp {
        return Err(LyricsError::Unsupported(
            "no timed lines (unsynchronized lyrics are not used)".into(),
        ));
    }

    // LRC offset: positive values make lyrics appear sooner.
    for e in &mut entries {
        e.time = (e.time - offset_ms).max(0);
        for w in &mut e.words {
            if w.0 >= 0 {
                w.0 = (w.0 - offset_ms).max(0);
            }
        }
    }
    entries.sort_by_key(|e| (e.time, e.order));

    // Merge equal timestamps deterministically (file order).
    let mut merged: Vec<RawEntry> = Vec::with_capacity(entries.len());
    for e in entries {
        match merged.last_mut() {
            Some(prev) if prev.time == e.time => {
                if !e.text.is_empty() {
                    report.merged_equal_timestamps += 1;
                    if !prev.text.is_empty() {
                        prev.text.push(' ');
                    }
                    prev.text.push_str(&e.text);
                    prev.words.extend(e.words);
                }
            }
            _ => merged.push(e),
        }
    }

    let duration = duration_ms.filter(|d| *d > 0);
    let mut lines = Vec::new();
    for (i, e) in merged.iter().enumerate() {
        if e.text.is_empty() {
            continue; // blank = instrumental gap marker
        }
        let start = e.time as u64;
        let mut end = match merged.get(i + 1) {
            Some(next) => next.time as u64,
            None => duration.unwrap_or(start + DEFAULT_LAST_LINE_MS),
        };
        if let Some(d) = duration {
            end = end.min(d);
        }
        if end <= start {
            // Line starts at/after the known duration: drop it rather than invent time.
            report.malformed_lines += 1;
            continue;
        }
        let words = if e.words.is_empty() {
            estimate_words(&e.text, start, end)
        } else {
            exact_words(&e.words, start, end)
        };
        lines.push(TimedLine {
            start_ms: start,
            end_ms: end,
            text: e.text.clone(),
            words,
        });
    }
    let fingerprint = fingerprint(&[b"lrc", src.as_bytes()]);
    let instrumental = lines.is_empty();
    Ok((
        TimedLyrics {
            lines,
            instrumental,
            fingerprint,
            format: "lrc".into(),
        },
        report,
    ))
}

fn exact_words(tags: &[(i64, String)], line_start: u64, line_end: u64) -> Vec<TimedWord> {
    let mut out: Vec<TimedWord> = Vec::with_capacity(tags.len().min(MAX_WORDS_PER_LINE));
    let mut prev = line_start;
    for (i, (t, text)) in tags.iter().take(MAX_WORDS_PER_LINE).enumerate() {
        // Clamp tags into the line and keep boundaries monotonic.
        let start = if *t < 0 {
            line_start
        } else {
            (*t as u64).clamp(prev, line_end)
        };
        let end = tags
            .get(i + 1)
            .map(|(n, _)| {
                if *n < 0 {
                    start
                } else {
                    (*n as u64).clamp(start, line_end)
                }
            })
            .unwrap_or(line_end);
        out.push(TimedWord {
            start_ms: start,
            end_ms: end,
            text: text.clone(),
            accuracy: TimingAccuracy::Exact,
        });
        prev = start;
    }
    out
}

fn syllables(word: &str) -> usize {
    const VOWELS: &str = "aeiouyàáâãäåèéêëìíîïòóôõöùúûüýÿæœ";
    let mut count = 0;
    let mut in_vowel = false;
    let mut letters = 0;
    for c in word.chars().flat_map(char::to_lowercase) {
        if c.is_alphabetic() {
            letters += 1;
        }
        let v = VOWELS.contains(c);
        if v && !in_vowel {
            count += 1;
        }
        in_vowel = v;
    }
    if count == 0 {
        // Non-Latin scripts or vowel-less tokens: scale by grapheme count.
        let g = word.graphemes(true).count();
        return if letters == 0 && g == 0 {
            1
        } else {
            g.div_ceil(2).max(1)
        };
    }
    count
}

/// Distribute a line's interval across its words with a syllable/character
/// heuristic. Always monotonic, ends exactly at `end`, marked `Estimated`.
pub fn estimate_words(text: &str, start: u64, end: u64) -> Vec<TimedWord> {
    let tokens: Vec<&str> = text.split_whitespace().take(MAX_WORDS_PER_LINE).collect();
    if tokens.is_empty() || end <= start {
        return Vec::new();
    }
    let weights: Vec<f64> = tokens
        .iter()
        .map(|t| {
            let pause = if t.ends_with([',', '.', '!', '?', ';', ':', '…']) {
                0.5
            } else {
                0.0
            };
            syllables(t) as f64 + t.graphemes(true).count() as f64 * 0.08 + 0.3 + pause
        })
        .collect();
    let span = end - start;
    let n = tokens.len() as u64;
    let floor = if span >= n * MIN_WORD_MS {
        MIN_WORD_MS
    } else {
        0
    };
    let distributable = (span - floor * n) as f64;
    let total: f64 = weights.iter().sum();

    let mut out = Vec::with_capacity(tokens.len());
    let mut acc = 0.0;
    let mut cursor = start;
    for (i, (tok, w)) in tokens.iter().zip(&weights).enumerate() {
        acc += w;
        let word_end = if i + 1 == tokens.len() {
            end
        } else {
            (start + floor * (i as u64 + 1) + (distributable * acc / total).round() as u64)
                .clamp(cursor, end)
        };
        out.push(TimedWord {
            start_ms: cursor,
            end_ms: word_end,
            text: (*tok).to_string(),
            accuracy: TimingAccuracy::Estimated,
        });
        cursor = word_end;
    }
    out
}

// ---------------------------------------------------------------------------
// Word-level JSON format ("spotvisual-words", version 1). See README.

#[derive(Deserialize)]
struct JsonDoc {
    format: Option<String>,
    version: u32,
    #[serde(default)]
    offset_ms: i64,
    #[serde(default)]
    instrumental: bool,
    #[serde(default)]
    lines: Vec<JsonLine>,
}

#[derive(Deserialize)]
struct JsonLine {
    start_ms: u64,
    end_ms: Option<u64>,
    text: Option<String>,
    #[serde(default)]
    words: Vec<JsonWord>,
}

#[derive(Deserialize)]
struct JsonWord {
    start_ms: u64,
    end_ms: u64,
    text: String,
}

pub fn parse_word_json(src: &str, duration_ms: Option<u64>) -> Result<TimedLyrics, LyricsError> {
    let doc: JsonDoc = serde_json::from_str(src).map_err(|e| LyricsError::Parse(e.to_string()))?;
    if doc
        .format
        .as_deref()
        .is_some_and(|f| f != "spotvisual-words")
        || doc.version != 1
    {
        return Err(LyricsError::Unsupported(
            "expected format spotvisual-words version 1".into(),
        ));
    }
    if doc.lines.len() > MAX_LINES {
        return Err(LyricsError::Parse(format!("more than {MAX_LINES} lines")));
    }
    let shift = |t: u64| (t as i64 - doc.offset_ms).max(0) as u64;
    let fingerprint = fingerprint(&[b"json", src.as_bytes()]);
    if doc.instrumental {
        return Ok(TimedLyrics::instrumental(fingerprint));
    }
    let mut raw: Vec<(usize, JsonLine)> = doc.lines.into_iter().enumerate().collect();
    raw.sort_by_key(|(i, l)| (l.start_ms, *i));
    let duration = duration_ms.filter(|d| *d > 0);
    let mut lines = Vec::with_capacity(raw.len());
    for idx in 0..raw.len() {
        let (_, l) = &raw[idx];
        let start = shift(l.start_ms);
        let next_start = raw.get(idx + 1).map(|(_, n)| shift(n.start_ms));
        let words_end = l.words.iter().map(|w| shift(w.end_ms)).max();
        let mut end = l
            .end_ms
            .map(shift)
            .or(words_end)
            .or(next_start)
            .or(duration)
            .unwrap_or(start + DEFAULT_LAST_LINE_MS);
        if let Some(d) = duration {
            end = end.min(d);
        }
        if end <= start {
            continue;
        }
        let text = match &l.text {
            Some(t) => t.trim().to_string(),
            None => l
                .words
                .iter()
                .map(|w| w.text.trim())
                .collect::<Vec<_>>()
                .join(" "),
        };
        if text.is_empty() || text.chars().count() > MAX_LINE_CHARS {
            continue;
        }
        let words = if l.words.is_empty() {
            estimate_words(&text, start, end)
        } else {
            let mut prev = start;
            l.words
                .iter()
                .take(MAX_WORDS_PER_LINE)
                .map(|w| {
                    let s = shift(w.start_ms).clamp(prev, end);
                    let e = shift(w.end_ms).clamp(s, end);
                    prev = s;
                    TimedWord {
                        start_ms: s,
                        end_ms: e,
                        text: w.text.trim().to_string(),
                        accuracy: TimingAccuracy::Exact,
                    }
                })
                .collect()
        };
        lines.push(TimedLine {
            start_ms: start,
            end_ms: end,
            text,
            words,
        });
    }
    let instrumental = lines.is_empty();
    Ok(TimedLyrics {
        lines,
        instrumental,
        fingerprint,
        format: "json".into(),
    })
}

/// Pick the importer by file extension (`.lrc` or `.json`).
pub fn parse_by_extension(
    path_ext: &str,
    src: &str,
    duration_ms: Option<u64>,
) -> Result<TimedLyrics, LyricsError> {
    match path_ext.to_ascii_lowercase().as_str() {
        "lrc" => parse_lrc(src, duration_ms).map(|(l, _)| l),
        "json" => parse_word_json(src, duration_ms),
        other => Err(LyricsError::Unsupported(format!(
            "unknown lyrics extension .{other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CITY: &str = "[ti:City Lights]\n[ar:SpotVisual Demo]\n[00:01.00]City lights begin to glow\n[00:04.00]We move where the night winds blow\n[00:07.00]Find a rhythm of our own\n";

    fn assert_monotonic(l: &TimedLyrics) {
        let mut prev = 0;
        for line in &l.lines {
            assert!(
                line.start_ms >= prev && line.end_ms > line.start_ms,
                "{line:?}"
            );
            prev = line.start_ms;
            let mut w_prev = line.start_ms;
            for w in &line.words {
                assert!(
                    w.start_ms >= w_prev && w.end_ms >= w.start_ms && w.end_ms <= line.end_ms,
                    "{w:?}"
                );
                w_prev = w.start_ms;
            }
        }
    }

    #[test]
    fn timestamps() {
        assert_eq!(parse_timestamp("00:01.00"), Some(1000));
        assert_eq!(parse_timestamp("01:02.5"), Some(62_500));
        assert_eq!(parse_timestamp("01:02.345"), Some(62_345));
        assert_eq!(parse_timestamp("1:02:34"), Some(62_340));
        assert_eq!(parse_timestamp("00:02"), Some(2000));
        for bad in [
            "",
            "ab:cd",
            "00:60.00",
            "00:1.00",
            "00:01.0000",
            "-1:00.00",
            "ti:x",
        ] {
            assert_eq!(parse_timestamp(bad), None, "{bad}");
        }
    }

    #[test]
    fn standard_lrc_infers_ends_and_estimates_words() {
        let (l, report) = parse_lrc(CITY, Some(10_000)).unwrap();
        assert_eq!(report, ParseReport::default());
        assert_eq!(l.lines.len(), 3);
        assert_eq!((l.lines[0].start_ms, l.lines[0].end_ms), (1000, 4000));
        assert_eq!((l.lines[2].start_ms, l.lines[2].end_ms), (7000, 10_000));
        assert_eq!(l.lines[0].words.len(), 5);
        assert!(
            l.lines[0]
                .words
                .iter()
                .all(|w| w.accuracy == TimingAccuracy::Estimated)
        );
        assert_eq!(l.lines[0].words.last().unwrap().end_ms, 4000);
        assert!(l.has_estimated_words());
        assert_monotonic(&l);
    }

    #[test]
    fn multiple_timestamps_offset_and_gaps() {
        let src = "[offset:500]\n[00:02.00][00:10.00]Chorus again\n[00:05.00]\n[00:06.00]Verse\n";
        let (l, _) = parse_lrc(src, None).unwrap();
        let starts: Vec<_> = l
            .lines
            .iter()
            .map(|x| (x.start_ms, x.text.as_str()))
            .collect();
        assert_eq!(
            starts,
            vec![
                (1500, "Chorus again"),
                (5500, "Verse"),
                (9500, "Chorus again")
            ]
        );
        // Blank line at 5.0s (4.5s after offset) ends the first chorus.
        assert_eq!(l.lines[0].end_ms, 4500);
        assert_eq!(l.lines[2].end_ms, 9500 + DEFAULT_LAST_LINE_MS);
        assert_monotonic(&l);
    }

    #[test]
    fn malformed_unicode_and_equal_timestamps() {
        let src = "garbage line\n[00:01.00]Ünïcødé 夜の街 ✨\n[00:01.00]same time\n[xx:yy]bad\n[00:03.00\n[00:04.00]end\n";
        let (l, report) = parse_lrc(src, Some(6000)).unwrap();
        assert_eq!(report.malformed_lines, 3);
        assert_eq!(report.merged_equal_timestamps, 1);
        assert_eq!(l.lines[0].text, "Ünïcødé 夜の街 ✨ same time");
        assert_eq!(l.lines.len(), 2);
        assert_monotonic(&l);
    }

    #[test]
    fn enhanced_lrc_word_tags_are_exact() {
        let src = "[00:01.00]<00:01.00>City <00:01.40>lights <00:02.10>glow\n[00:03.00]next\n";
        let (l, _) = parse_lrc(src, None).unwrap();
        let w: Vec<_> = l.lines[0]
            .words
            .iter()
            .map(|w| (w.text.as_str(), w.start_ms, w.end_ms, w.accuracy))
            .collect();
        assert_eq!(
            w,
            vec![
                ("City", 1000, 1400, TimingAccuracy::Exact),
                ("lights", 1400, 2100, TimingAccuracy::Exact),
                ("glow", 2100, 3000, TimingAccuracy::Exact),
            ]
        );
        assert_eq!(l.lines[0].text, "City lights glow");
    }

    #[test]
    fn no_timestamps_is_unsupported_and_blank_only_is_instrumental() {
        assert!(matches!(
            parse_lrc("just words\nmore", None),
            Err(LyricsError::Unsupported(_))
        ));
        let (l, _) = parse_lrc("[00:01.00]\n[00:05.00]\n", None).unwrap();
        assert!(l.instrumental && l.lines.is_empty());
    }

    #[test]
    fn estimate_words_is_monotonic_with_min_duration() {
        let w = estimate_words("a bb ccc, extraordinary!", 0, 2000);
        assert_eq!(w.len(), 4);
        assert_eq!(w[0].start_ms, 0);
        assert_eq!(w.last().unwrap().end_ms, 2000);
        assert!(w.iter().all(|x| x.end_ms - x.start_ms >= MIN_WORD_MS));
        assert!(w.windows(2).all(|p| p[0].end_ms == p[1].start_ms));
        // Too short for the floor: still monotonic and complete.
        let tight = estimate_words("one two three four five", 0, 100);
        assert_eq!(tight.last().unwrap().end_ms, 100);
        assert!(tight.windows(2).all(|p| p[0].end_ms <= p[1].start_ms));
        assert!(estimate_words("   ", 0, 100).is_empty());
    }

    #[test]
    fn word_json_roundtrip_and_bounds() {
        let src = r#"{"format":"spotvisual-words","version":1,"offset_ms":100,"lines":[
            {"start_ms":3000,"text":"Second line"},
            {"start_ms":1000,"end_ms":2500,"words":[{"text":"Neon","start_ms":1000,"end_ms":1500},{"text":"rain","start_ms":1400,"end_ms":9999}]}
        ]}"#;
        let l = parse_word_json(src, Some(5000)).unwrap();
        assert_eq!(l.lines[0].text, "Neon rain");
        assert_eq!((l.lines[0].start_ms, l.lines[0].end_ms), (900, 2400));
        assert_eq!(l.lines[0].words[1].end_ms, 2400, "clamped into line");
        assert_eq!(l.lines[1].end_ms, 5000, "last line ends at duration");
        assert_eq!(l.lines[1].words[0].accuracy, TimingAccuracy::Estimated);
        assert_monotonic(&l);
        assert!(parse_word_json(r#"{"version":2}"#, None).is_err());
        assert!(parse_word_json("{", None).is_err());
        assert!(
            parse_word_json(r#"{"version":1,"instrumental":true}"#, None)
                .unwrap()
                .instrumental
        );
    }

    #[test]
    fn fingerprint_changes_with_content() {
        let a = parse_lrc(CITY, None).unwrap().0.fingerprint;
        let b = parse_lrc(&CITY.replace("glow", "shine"), None)
            .unwrap()
            .0
            .fingerprint;
        assert_ne!(a, b);
    }
}
