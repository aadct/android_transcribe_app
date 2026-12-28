//! Pure-Rust core for Offline Recorder & Synced Notes.
//!
//! Deliberately uses ONLY `std` so it compiles and unit-tests cleanly on any
//! host via `rustc --edition 2021 --test src/recorder_core.rs` without needing
//! `cmake` or the Android NDK.

use std::fmt::Write as _;

pub const SAMPLE_RATE: u32 = 16_000;
pub const CHANNELS: u16 = 1;
pub const BITS_PER_SAMPLE: u16 = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedItem {
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawToken {
    pub text: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub word_index: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawWord {
    pub text: String,
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSegment {
    pub text: String,
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptData {
    pub granularity: String,
    pub duration_ms: u64,
    pub model: String,
    pub text: String,
    pub words: Vec<TimedItem>,
    pub segments: Vec<TimedItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteMeta {
    pub id: String,
    pub title: String,
    pub created_at_ms: u64,
    pub duration_ms: u64,
    pub status: String,
    pub granularity: String,
    pub model: String,
    pub preview: String,
    pub word_count: usize,
    pub segment_count: usize,
    pub error: Option<String>,
}

/// Validates a note ID (`[A-Za-z0-9_-]{1,64}`) to prevent path traversal.
pub fn is_valid_note_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Builds a standard 44-byte RIFF/WAVE PCM header (little-endian).
pub fn wav_header(
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    data_bytes: u32,
) -> [u8; 44] {
    let block_align = channels.saturating_mul(bits_per_sample / 8);
    let byte_rate = sample_rate.saturating_mul(block_align as u32);
    let riff_size = 36u32.saturating_add(data_bytes);

    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&riff_size.to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM format tag
    h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&block_align.to_le_bytes());
    h[34..36].copy_from_slice(&bits_per_sample.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    h
}

/// Converts normalized `f32` samples (`[-1.0, 1.0]`) to little-endian signed 16-bit PCM bytes.
pub fn samples_to_i16_le(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        let clamped = if s.is_nan() { 0.0 } else { s.clamp(-1.0, 1.0) };
        let scaled = (clamped * 32767.0).round() as i16;
        out.extend_from_slice(&scaled.to_le_bytes());
    }
    out
}

/// Parses a 16-bit signed LE PCM mono WAV file, scanning chunks properly so
/// metadata chunks (e.g. `LIST`) before `data` do not break decoding.
pub fn parse_wav_i16_mono_16k(bytes: &[u8]) -> Result<(u32, Vec<f32>), String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".to_string());
    }

    let mut pos = 12usize;
    let mut fmt_info: Option<(u16, u16, u32, u16)> = None;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        let end = pos.checked_add(size).unwrap_or(bytes.len()).min(bytes.len());
        let chunk = &bytes[pos..end];

        if id == b"fmt " {
            if chunk.len() < 16 {
                return Err("truncated fmt chunk".to_string());
            }
            let audio_format = u16::from_le_bytes([chunk[0], chunk[1]]);
            let channels = u16::from_le_bytes([chunk[2], chunk[3]]);
            let sample_rate = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
            let bits = u16::from_le_bytes([chunk[14], chunk[15]]);
            fmt_info = Some((audio_format, channels, sample_rate, bits));
        } else if id == b"data" {
            data_slice = Some(chunk);
            if fmt_info.is_some() {
                break;
            }
        }

        // Chunks are word-aligned (padded to even byte boundary).
        pos = end + (size & 1);
    }

    let (audio_format, channels, sample_rate, bits) =
        fmt_info.ok_or_else(|| "missing fmt chunk".to_string())?;
    if audio_format != 1 {
        return Err(format!("unsupported WAV format tag: {}", audio_format));
    }
    if channels != 1 {
        return Err(format!("expected mono WAV, got {} channels", channels));
    }
    if bits != 16 {
        return Err(format!("expected 16-bit PCM WAV, got {}-bit", bits));
    }
    let data = data_slice.ok_or_else(|| "missing data chunk".to_string())?;
    let sample_count = data.len() / 2;
    let mut samples = Vec::with_capacity(sample_count);
    for pair in data.chunks_exact(2) {
        let v = i16::from_le_bytes([pair[0], pair[1]]);
        samples.push(v as f32 / 32768.0);
    }
    Ok((sample_rate, samples))
}

pub fn samples_duration_ms(num_samples: u64, sample_rate: u32) -> u64 {
    if sample_rate == 0 {
        return 0;
    }
    num_samples.saturating_mul(1000) / sample_rate as u64
}

fn is_special_tag(text: &str) -> bool {
    let t = text.trim();
    t.starts_with("<|") && t.ends_with("|>") && t.len() >= 4
}

fn is_trailing_punctuation(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty()
        && t.chars().all(|c| {
            matches!(
                c,
                '.' | ',' | '!' | '?' | ';' | ':' | '»' | ')' | '"' | '”' | '’' | '%' | '…'
            )
        })
}

fn shift_ms(raw: i64, offset_ms: u64) -> u64 {
    let base = if raw < 0 { 0u64 } else { raw as u64 };
    base.saturating_add(offset_ms)
}

/// Merges subword tokens (from `transcribe-cpp` `Transcript.tokens`) into words.
/// Uses `word_index >= 0` when consistently populated; otherwise falls back to
/// SentencePiece leading `'▁'` / ASCII space boundaries and attaches standalone
/// punctuation to the preceding word.
pub fn merge_tokens_into_words(tokens: &[RawToken], offset_ms: u64) -> Vec<TimedItem> {
    let usable: Vec<&RawToken> = tokens
        .iter()
        .filter(|t| !t.text.is_empty() && !is_special_tag(&t.text))
        .collect();
    if usable.is_empty() {
        return Vec::new();
    }

    let has_word_index = usable.iter().all(|t| t.word_index >= 0)
        && usable.iter().any(|t| t.word_index != usable[0].word_index);

    let mut out: Vec<TimedItem> = Vec::new();

    if has_word_index {
        let mut last_idx: Option<i32> = None;
        for tok in usable {
            let clean = tok.text.replace('\u{2581}', " ");
            let piece = clean.trim();
            if piece.is_empty() {
                continue;
            }
            let start = shift_ms(tok.start_ms, offset_ms);
            let end = shift_ms(tok.end_ms, offset_ms).max(start);

            let same_word = last_idx == Some(tok.word_index);
            if same_word {
                if let Some(prev) = out.last_mut() {
                    prev.text.push_str(piece);
                    prev.end_ms = prev.end_ms.max(end);
                    prev.start_ms = prev.start_ms.min(start);
                }
            } else if is_trailing_punctuation(piece) && !out.is_empty() {
                if let Some(prev) = out.last_mut() {
                    prev.text.push_str(piece);
                    prev.end_ms = prev.end_ms.max(end);
                    prev.start_ms = prev.start_ms.min(start);
                }
                last_idx = Some(tok.word_index);
            } else {
                out.push(TimedItem {
                    text: piece.to_string(),
                    start_ms: start,
                    end_ms: end,
                });
                last_idx = Some(tok.word_index);
            }
        }
        return out;
    }

    for tok in usable {
        let starts_boundary =
            tok.text.starts_with('\u{2581}') || tok.text.starts_with(' ') || tok.text.starts_with('\t');
        let clean = tok.text.replace('\u{2581}', " ");
        let piece = clean.trim();
        if piece.is_empty() {
            continue;
        }
        let start = shift_ms(tok.start_ms, offset_ms);
        let end = shift_ms(tok.end_ms, offset_ms).max(start);

        if out.is_empty() {
            out.push(TimedItem {
                text: piece.to_string(),
                start_ms: start,
                end_ms: end,
            });
        } else if is_trailing_punctuation(piece) || !starts_boundary {
            if let Some(prev) = out.last_mut() {
                prev.text.push_str(piece);
                prev.end_ms = prev.end_ms.max(end);
                prev.start_ms = prev.start_ms.min(start);
            }
        } else {
            out.push(TimedItem {
                text: piece.to_string(),
                start_ms: start,
                end_ms: end,
            });
        }
    }

    out
}

pub fn raw_words_to_items(words: &[RawWord], offset_ms: u64) -> Vec<TimedItem> {
    words
        .iter()
        .filter_map(|w| {
            let text = w.text.trim();
            if text.is_empty() || is_special_tag(text) {
                return None;
            }
            let start = shift_ms(w.start_ms, offset_ms);
            let end = shift_ms(w.end_ms, offset_ms).max(start);
            Some(TimedItem {
                text: text.to_string(),
                start_ms: start,
                end_ms: end,
            })
        })
        .collect()
}

pub fn raw_segments_to_items(segments: &[RawSegment], offset_ms: u64) -> Vec<TimedItem> {
    segments
        .iter()
        .filter_map(|s| {
            let text = s.text.trim();
            if text.is_empty() || is_special_tag(text) {
                return None;
            }
            let start = shift_ms(s.start_ms, offset_ms);
            let end = shift_ms(s.end_ms, offset_ms).max(start);
            Some(TimedItem {
                text: text.to_string(),
                start_ms: start,
                end_ms: end,
            })
        })
        .collect()
}

/// True when items carry real, non-degenerate timing suitable for karaoke sync.
pub fn has_usable_timestamps(items: &[TimedItem], duration_ms: u64) -> bool {
    if items.is_empty() {
        return false;
    }
    if duration_ms <= 500 {
        return true;
    }
    if items.len() <= 2 {
        return items.iter().any(|it| it.end_ms > 0);
    }
    let timed_count = items
        .iter()
        .filter(|it| it.start_ms > 0 || it.end_ms > 0)
        .count();
    let max_end = items.iter().map(|it| it.end_ms).max().unwrap_or(0);
    let min_start = items.iter().map(|it| it.start_ms).min().unwrap_or(0);
    max_end > 0 && timed_count * 2 >= items.len() && max_end > min_start
}

/// Drops empty items, trims text, clamps bounds to `max(duration_ms, last_end_ms)`,
/// and enforces monotonic non-decreasing `start_ms` with `end_ms >= start_ms`.
pub fn normalize_items(items: Vec<TimedItem>, duration_ms: u64) -> Vec<TimedItem> {
    let max_seen_end = items.iter().map(|i| i.end_ms).max().unwrap_or(0);
    let upper = duration_ms.max(max_seen_end);

    let mut out = Vec::with_capacity(items.len());
    let mut prev_start = 0u64;
    for item in items {
        let text = item.text.trim();
        if text.is_empty() {
            continue;
        }
        let mut start = item.start_ms.min(upper);
        if start < prev_start {
            start = prev_start;
        }
        let end = item.end_ms.min(upper).max(start);
        prev_start = start;
        out.push(TimedItem {
            text: text.to_string(),
            start_ms: start,
            end_ms: end,
        });
    }
    out
}

fn ends_sentence(word: &str) -> bool {
    word.ends_with('.') || word.ends_with('!') || word.ends_with('?') || word.ends_with('…')
}

/// Groups timed words into readable subtitle/export segments.
/// Splits on pause >= `pause_gap_ms` (default 600 ms), sentence-ending
/// punctuation, or `max_words` (default 12).
pub fn group_words_into_segments(
    words: &[TimedItem],
    pause_gap_ms: u64,
    max_words: usize,
) -> Vec<TimedItem> {
    if words.is_empty() {
        return Vec::new();
    }
    let limit = max_words.max(1);
    let mut segments = Vec::new();
    let mut buf = String::new();
    let mut seg_start = words[0].start_ms;
    let mut seg_end = words[0].end_ms;
    let mut count = 0usize;

    for (i, w) in words.iter().enumerate() {
        let pause_split = i > 0 && w.start_ms.saturating_sub(seg_end) >= pause_gap_ms;
        if pause_split && !buf.is_empty() {
            segments.push(TimedItem {
                text: buf.trim().to_string(),
                start_ms: seg_start,
                end_ms: seg_end.max(seg_start),
            });
            buf.clear();
            count = 0;
        }
        if buf.is_empty() {
            seg_start = w.start_ms;
        } else {
            buf.push(' ');
        }
        buf.push_str(w.text.trim());
        seg_end = w.end_ms.max(seg_start);
        count += 1;

        if ends_sentence(&w.text) || count >= limit {
            segments.push(TimedItem {
                text: buf.trim().to_string(),
                start_ms: seg_start,
                end_ms: seg_end.max(seg_start),
            });
            buf.clear();
            count = 0;
        }
    }
    if !buf.is_empty() {
        segments.push(TimedItem {
            text: buf.trim().to_string(),
            start_ms: seg_start,
            end_ms: seg_end.max(seg_start),
        });
    }
    segments
}

/// Adaptive 20 ms frame-energy VAD producing sorted, non-overlapping
/// `(start_sample, end_sample)` speech segments. Used as fallback when a model
/// does not emit usable timestamps.
pub fn detect_energy_segments(
    samples: &[f32],
    sample_rate: u32,
    max_seg_ms: u64,
) -> Vec<(usize, usize)> {
    if samples.is_empty() || sample_rate == 0 {
        return Vec::new();
    }
    let frame = ((sample_rate as usize) * 20) / 1000; // 20 ms
    if frame == 0 || samples.len() < frame {
        return Vec::new();
    }

    let mut prev: Option<f32> = None;
    let smoothed: Vec<Option<f32>> = samples
        .chunks(frame)
        .map(|chunk| {
            let energy = chunk.iter().map(|x| x * x).sum::<f32>() / chunk.len() as f32;
            let db = 10.0 * (energy + 1e-10).log10();
            if db < -90.0 {
                prev = None;
                return None;
            }
            let s = prev.map_or(db, |p| 0.5 * p + 0.5 * db);
            prev = Some(s);
            Some(s)
        })
        .collect();

    let mut live: Vec<f32> = smoothed.iter().flatten().copied().collect();
    if live.is_empty() {
        return Vec::new();
    }
    live.sort_by(|a, b| a.total_cmp(b));
    let floor = live[((live.len() - 1) as f32 * 0.1) as usize];

    let min_voiced_frames = 3usize; // 60 ms
    let mut raw_ranges: Vec<(usize, usize)> = Vec::new();
    let mut run = 0usize;
    let mut active_start: Option<usize> = None;
    let mut last_voiced_end = 0usize;

    for (i, s) in smoothed.iter().enumerate() {
        let voiced = s.is_some_and(|v| v > floor + 10.0 && v > -55.0);
        if voiced {
            run += 1;
            if run >= min_voiced_frames {
                if active_start.is_none() {
                    active_start = Some((i + 1 - run) * frame);
                }
                last_voiced_end = ((i + 1) * frame).min(samples.len());
            }
        } else {
            if let Some(st) = active_start.take() {
                raw_ranges.push((st, last_voiced_end));
            }
            run = 0;
        }
    }
    if let Some(st) = active_start {
        raw_ranges.push((st, last_voiced_end));
    }
    if raw_ranges.is_empty() {
        return Vec::new();
    }

    // Merge gaps < 350 ms.
    let merge_gap = ((sample_rate as usize) * 350) / 1000;
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(raw_ranges.len());
    for (st, en) in raw_ranges {
        if let Some(prev) = merged.last_mut() {
            if st.saturating_sub(prev.1) < merge_gap {
                prev.1 = prev.1.max(en);
                continue;
            }
        }
        merged.push((st, en));
    }

    // Pad +/- 120 ms clamped to neighbor midpoints and audio bounds.
    let pad = ((sample_rate as usize) * 120) / 1000;
    let min_seg = ((sample_rate as usize) * 200) / 1000;
    let mut padded: Vec<(usize, usize)> = Vec::new();
    for i in 0..merged.len() {
        let (st, en) = merged[i];
        let left_bound = if i == 0 {
            0
        } else {
            (merged[i - 1].1 + st) / 2
        };
        let right_bound = if i + 1 == merged.len() {
            samples.len()
        } else {
            (en + merged[i + 1].0) / 2
        };
        let p_start = st.saturating_sub(pad).max(left_bound);
        let p_end = (en + pad).min(right_bound).min(samples.len());
        if p_end.saturating_sub(p_start) >= min_seg {
            padded.push((p_start, p_end));
        }
    }

    // Split segments longer than max_seg_ms at quietest 100 ms window in last 5 s.
    let max_samples = ((sample_rate as u64).saturating_mul(max_seg_ms) / 1000) as usize;
    let search_back = ((sample_rate as usize) * 5).min(max_samples / 2);
    let win = ((sample_rate as usize) * 100) / 1000;
    if max_samples == 0 || win == 0 {
        return padded;
    }

    let mut final_segs: Vec<(usize, usize)> = Vec::new();
    for (mut cur, end) in padded {
        while end.saturating_sub(cur) > max_samples {
            let hard = cur + max_samples;
            let search_from = hard.saturating_sub(search_back).max(cur + win);
            let split = quietest_window_center(samples, search_from, hard, win);
            let split = split.max(cur + 1).min(end - 1);
            final_segs.push((cur, split));
            cur = split;
        }
        if end.saturating_sub(cur) >= min_seg {
            final_segs.push((cur, end));
        } else if let Some(prev) = final_segs.last_mut() {
            prev.1 = end;
        } else if end > cur {
            final_segs.push((cur, end));
        }
    }
    final_segs
}

fn quietest_window_center(samples: &[f32], from: usize, to: usize, win: usize) -> usize {
    if from + win > to {
        return to;
    }
    let step = (win / 2).max(1);
    let mut best_pos = to;
    let mut best_energy = f32::MAX;
    let mut i = from;
    while i + win <= to {
        let e: f32 = samples[i..i + win].iter().map(|x| x * x).sum();
        if e < best_energy {
            best_energy = e;
            best_pos = i + win / 2;
        }
        i += step;
    }
    best_pos
}

/// Collapses whitespace and truncates cleanly on a UTF-8 char boundary.
pub fn make_preview(text: &str, max_chars: usize) -> String {
    let mut collapsed = String::new();
    for word in text.split_whitespace() {
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(word);
    }
    if max_chars == 0 || collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let mut out = String::new();
    for (i, ch) in collapsed.chars().enumerate() {
        if i >= max_chars.saturating_sub(1) {
            break;
        }
        out.push(ch);
    }
    let trimmed = out.trim_end();
    format!("{}…", trimmed)
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn push_items_json(out: &mut String, items: &[TimedItem]) {
    out.push('[');
    for (i, it) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"text\":\"{}\",\"start_ms\":{},\"end_ms\":{}}}",
            json_escape(&it.text),
            it.start_ms,
            it.end_ms
        );
    }
    out.push(']');
}

pub fn format_transcript_json(t: &TranscriptData) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "{{\"version\":1,\"granularity\":\"{}\",\"duration_ms\":{},\"model\":\"{}\",\"text\":\"{}\",\"words\":",
        json_escape(&t.granularity),
        t.duration_ms,
        json_escape(&t.model),
        json_escape(&t.text)
    );
    push_items_json(&mut out, &t.words);
    out.push_str(",\"segments\":");
    push_items_json(&mut out, &t.segments);
    out.push('}');
    out
}

pub fn format_meta_json(m: &NoteMeta) -> String {
    let error_json = match &m.error {
        Some(e) => format!("\"{}\"", json_escape(e)),
        None => "null".to_string(),
    };
    format!(
        "{{\"id\":\"{}\",\"title\":\"{}\",\"created_at_ms\":{},\"duration_ms\":{},\"status\":\"{}\",\"granularity\":\"{}\",\"model\":\"{}\",\"preview\":\"{}\",\"word_count\":{},\"segment_count\":{},\"error\":{}}}",
        json_escape(&m.id),
        json_escape(&m.title),
        m.created_at_ms,
        m.duration_ms,
        json_escape(&m.status),
        json_escape(&m.granularity),
        json_escape(&m.model),
        json_escape(&m.preview),
        m.word_count,
        m.segment_count,
        error_json
    )
}

pub fn format_srt_time(ms: u64) -> String {
    let total_secs = ms / 1000;
    let millis = ms % 1000;
    let secs = total_secs % 60;
    let total_mins = total_secs / 60;
    let mins = total_mins % 60;
    let hours = total_mins / 60;
    format!("{:02}:{:02}:{:02},{:03}", hours, mins, secs, millis)
}

pub fn format_mm_ss(ms: u64) -> String {
    let total_secs = ms / 1000;
    let secs = total_secs % 60;
    let total_mins = total_secs / 60;
    let mins = total_mins % 60;
    let hours = total_mins / 60;
    if hours > 0 {
        format!("{}:{:02}:{:02}", hours, mins, secs)
    } else {
        format!("{:02}:{:02}", mins, secs)
    }
}

pub fn format_txt(t: &TranscriptData) -> String {
    let body = if !t.text.trim().is_empty() {
        t.text.trim().to_string()
    } else {
        t.segments
            .iter()
            .map(|s| s.text.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    };
    if body.is_empty() {
        String::new()
    } else {
        format!("{}\n", body)
    }
}

pub fn format_md(title: &str, date_str: &str, t: &TranscriptData) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# {}\n", title.trim());
    let _ = writeln!(out, "- **Date:** {}", date_str.trim());
    let _ = writeln!(out, "- **Duration:** {}", format_mm_ss(t.duration_ms));
    let _ = writeln!(out, "- **Sync:** {}\n", t.granularity);
    if !t.segments.is_empty() {
        for (i, seg) in t.segments.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            let _ = writeln!(out, "**[{}]** {}", format_mm_ss(seg.start_ms), seg.text.trim());
        }
    } else if !t.text.trim().is_empty() {
        let _ = writeln!(out, "{}", t.text.trim());
    }
    out
}

pub fn format_srt(t: &TranscriptData) -> String {
    let mut out = String::new();
    let mut cue = 1usize;
    for seg in &t.segments {
        let text = seg.text.trim();
        if text.is_empty() {
            continue;
        }
        let end = if seg.end_ms > seg.start_ms {
            seg.end_ms
        } else {
            seg.start_ms.saturating_add(200)
        };
        if cue > 1 {
            out.push('\n');
        }
        let _ = writeln!(out, "{}", cue);
        let _ = writeln!(
            out,
            "{} --> {}",
            format_srt_time(seg.start_ms),
            format_srt_time(end)
        );
        let _ = writeln!(out, "{}", text);
        cue += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_and_roundtrip_pcm16() {
        let input = vec![0.0f32, 0.5, -0.5, 2.5, -2.5, f32::NAN];
        let pcm = samples_to_i16_le(&input);
        let header = wav_header(16_000, 1, 16, pcm.len() as u32);
        assert_eq!(&header[0..4], b"RIFF");
        assert_eq!(&header[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(header[4..8].try_into().unwrap()), 36 + pcm.len() as u32);
        assert_eq!(u32::from_le_bytes(header[40..44].try_into().unwrap()), pcm.len() as u32);

        // Build WAV with an extra LIST chunk before data to verify chunk scanner.
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        let list_payload = b"INFODATA!"; // odd length (9 bytes) tests padding
        let riff_len = 4 + 24 + (8 + list_payload.len() + 1) + 8 + pcm.len();
        wav.extend_from_slice(&(riff_len as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(&header[12..36]); // fmt chunk
        wav.extend_from_slice(b"LIST");
        wav.extend_from_slice(&(list_payload.len() as u32).to_le_bytes());
        wav.extend_from_slice(list_payload);
        wav.push(0); // pad byte
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        wav.extend_from_slice(&pcm);

        let (sr, decoded) = parse_wav_i16_mono_16k(&wav).expect("parse wav");
        assert_eq!(sr, 16_000);
        assert_eq!(decoded.len(), input.len());
        assert!((decoded[0] - 0.0).abs() < 0.001);
        assert!((decoded[1] - 0.5).abs() < 0.001);
        assert!((decoded[2] + 0.5).abs() < 0.001);
        assert!(decoded[3] > 0.99);
        assert!(decoded[4] < -0.99);
        assert_eq!(decoded[5], 0.0);
        assert_eq!(samples_duration_ms(16_000, 16_000), 1000);
        assert_eq!(samples_duration_ms(8_000, 16_000), 500);
    }

    #[test]
    fn merge_sentencepiece_cyrillic_and_punctuation() {
        let tokens = vec![
            RawToken { text: "<|start|>".into(), start_ms: 0, end_ms: 0, word_index: -1 },
            RawToken { text: "\u{2581}При".into(), start_ms: 100, end_ms: 250, word_index: -1 },
            RawToken { text: "вет".into(), start_ms: 250, end_ms: 420, word_index: -1 },
            RawToken { text: ",".into(), start_ms: 420, end_ms: 460, word_index: -1 },
            RawToken { text: "\u{2581}мир".into(), start_ms: 500, end_ms: 780, word_index: -1 },
            RawToken { text: "!".into(), start_ms: 780, end_ms: 820, word_index: -1 },
            RawToken { text: "<|endoftext|>".into(), start_ms: 820, end_ms: 900, word_index: -1 },
        ];
        let words = merge_tokens_into_words(&tokens, 1_000);
        assert_eq!(words.len(), 2);
        assert_eq!(words[0], TimedItem { text: "Привет,".into(), start_ms: 1_100, end_ms: 1_460 });
        assert_eq!(words[1], TimedItem { text: "мир!".into(), start_ms: 1_500, end_ms: 1_820 });
    }

    #[test]
    fn merge_tokens_by_word_index() {
        let tokens = vec![
            RawToken { text: "Hel".into(), start_ms: 10, end_ms: 90, word_index: 0 },
            RawToken { text: "lo".into(), start_ms: 90, end_ms: 180, word_index: 0 },
            RawToken { text: "wor".into(), start_ms: 220, end_ms: 310, word_index: 1 },
            RawToken { text: "ld".into(), start_ms: 310, end_ms: 420, word_index: 1 },
            RawToken { text: ".".into(), start_ms: 420, end_ms: 450, word_index: 2 },
        ];
        let words = merge_tokens_into_words(&tokens, 0);
        assert_eq!(words.len(), 2);
        assert_eq!(words[0], TimedItem { text: "Hello".into(), start_ms: 10, end_ms: 180 });
        assert_eq!(words[1], TimedItem { text: "world.".into(), start_ms: 220, end_ms: 450 });
    }

    #[test]
    fn normalize_items_enforces_monotonic_and_clamps() {
        let items = vec![
            TimedItem { text: "   ".into(), start_ms: 10, end_ms: 20 },
            TimedItem { text: " first ".into(), start_ms: 300, end_ms: 200 },
            TimedItem { text: "second".into(), start_ms: 100, end_ms: 5_000 },
        ];
        let norm = normalize_items(items, 1_500);
        assert_eq!(norm.len(), 2);
        assert_eq!(norm[0], TimedItem { text: "first".into(), start_ms: 300, end_ms: 300 });
        assert_eq!(norm[1], TimedItem { text: "second".into(), start_ms: 300, end_ms: 5_000 });
    }

    #[test]
    fn detect_energy_segments_finds_two_phrases_and_splits_long_speech() {
        let sr = 16_000u32;
        let mut samples = vec![0.001f32; sr as usize * 4]; // quiet noise floor
        // Phrase 1: 0.4s..1.0s
        for i in (sr as usize * 4 / 10)..(sr as usize) {
            samples[i] = 0.2 * ((i as f32) * 0.1).sin();
        }
        // Phrase 2: 2.0s..3.0s
        for i in (sr as usize * 2)..(sr as usize * 3) {
            samples[i] = 0.2 * ((i as f32) * 0.1).sin();
        }
        let segs = detect_energy_segments(&samples, sr, 30_000);
        assert_eq!(segs.len(), 2);
        assert!(segs[0].1 < segs[1].0);

        // Long 12 s speech (after 1.5 s quiet floor) split with max_seg_ms = 5_000
        let mut long_samples = vec![0.001f32; sr as usize * 14];
        for i in (sr as usize * 15 / 10)..(sr as usize * 135 / 10) {
            let t = i as f32 / sr as f32;
            // Quiet dips around 5.8s and 10.3s (300 ms, still merged into one phrase)
            let amp = if (t > 5.7 && t < 6.0) || (t > 10.2 && t < 10.5) { 0.002 } else { 0.2 };
            long_samples[i] = amp * ((i as f32) * 0.1).sin();
        }
        let long_segs = detect_energy_segments(&long_samples, sr, 5_000);
        assert!(long_segs.len() >= 3, "expected >= 3 segments, got {:?}", long_segs);
        for w in long_segs.windows(2) {
            assert!(w[0].1 <= w[1].0);
        }
    }

    #[test]
    fn json_escape_and_serialization_handles_quotes_newlines_cyrillic_ctrl() {
        let escaped = json_escape("Привет \"мир\"\n\t\\x\x07");
        assert_eq!(escaped, "Привет \\\"мир\\\"\\n\\t\\\\x\\u0007");
        let t = TranscriptData {
            granularity: "word".into(),
            duration_ms: 2_000,
            model: "gigaam-v4.gguf".into(),
            text: "Привет \"мир\"\n".into(),
            words: vec![TimedItem { text: "Привет".into(), start_ms: 0, end_ms: 500 }],
            segments: vec![TimedItem { text: "Привет \"мир\"".into(), start_ms: 0, end_ms: 1_200 }],
        };
        let j = format_transcript_json(&t);
        assert!(j.contains("\"version\":1"));
        assert!(j.contains("\\\"мир\\\""));
        assert!(j.contains("\\n"));

        let m = NoteMeta {
            id: "rec_1".into(),
            title: "Тест".into(),
            created_at_ms: 123,
            duration_ms: 2_000,
            status: "ready".into(),
            granularity: "word".into(),
            model: "gigaam".into(),
            preview: make_preview("  один   два  три ", 10),
            word_count: 1,
            segment_count: 1,
            error: None,
        };
        let mj = format_meta_json(&m);
        assert!(mj.contains("\"error\":null"));
        assert!(mj.contains("\"preview\":\"один два…\""));
    }

    #[test]
    fn format_srt_and_md_and_txt_valid_output() {
        assert_eq!(format_srt_time(3_723_456), "01:02:03,456");
        assert_eq!(format_mm_ss(65_000), "01:05");
        assert_eq!(format_mm_ss(3_723_000), "1:02:03");

        let t = TranscriptData {
            granularity: "segment".into(),
            duration_ms: 3_725_000,
            model: "gigaam".into(),
            text: "Привет мир. Второй фрагмент.".into(),
            words: vec![],
            segments: vec![
                TimedItem { text: "Привет мир.".into(), start_ms: 500, end_ms: 500 },
                TimedItem { text: "Второй фрагмент.".into(), start_ms: 3_723_456, end_ms: 3_724_900 },
            ],
        };
        let srt = format_srt(&t);
        assert!(srt.contains("1\n00:00:00,500 --> 00:00:00,700\nПривет мир.\n"));
        assert!(srt.contains("2\n01:02:03,456 --> 01:02:04,900\nВторой фрагмент.\n"));
        let md = format_md("Заметка", "2026-12-28 16:45", &t);
        assert!(md.starts_with("# Заметка\n"));
        assert!(md.contains("**[00:00]** Привет мир."));
        assert!(md.contains("**[1:02:03]** Второй фрагмент."));
        assert_eq!(format_txt(&t), "Привет мир. Второй фрагмент.\n");
    }

    #[test]
    fn note_id_validation_rejects_traversal() {
        assert!(is_valid_note_id("rec_20261228_164500_a1b2"));
        assert!(is_valid_note_id("note-1"));
        assert!(!is_valid_note_id(""));
        assert!(!is_valid_note_id("."));
        assert!(!is_valid_note_id(".."));
        assert!(!is_valid_note_id("../secret"));
        assert!(!is_valid_note_id("a/b"));
        assert!(!is_valid_note_id("a\\b"));
        assert!(!is_valid_note_id("тест"));
        assert!(!is_valid_note_id(&"a".repeat(65)));
    }

    #[test]
    fn group_words_into_segments_splits_on_pause_and_punctuation() {
        let words = vec![
            TimedItem { text: "Привет".into(), start_ms: 0, end_ms: 300 },
            TimedItem { text: "мир.".into(), start_ms: 350, end_ms: 700 },
            TimedItem { text: "Как".into(), start_ms: 750, end_ms: 950 },
            TimedItem { text: "дела".into(), start_ms: 1_800, end_ms: 2_100 }, // 850 ms pause
            TimedItem { text: "сегодня".into(), start_ms: 2_150, end_ms: 2_500 },
        ];
        let segs = group_words_into_segments(&words, 600, 12);
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0].text, "Привет мир.");
        assert_eq!(segs[1].text, "Как");
        assert_eq!(segs[2].text, "дела сегодня");
    }

    #[test]
    fn has_usable_timestamps_rejects_degenerate_single_stamp() {
        let bad = vec![
            TimedItem { text: "раз".into(), start_ms: 0, end_ms: 0 },
            TimedItem { text: "два".into(), start_ms: 0, end_ms: 0 },
            TimedItem { text: "три".into(), start_ms: 0, end_ms: 0 },
            TimedItem { text: "четыре".into(), start_ms: 0, end_ms: 15_000 },
        ];
        assert!(!has_usable_timestamps(&bad, 15_000));

        let rnnt_points = vec![
            TimedItem { text: "раз".into(), start_ms: 200, end_ms: 200 },
            TimedItem { text: "два".into(), start_ms: 600, end_ms: 600 },
            TimedItem { text: "три".into(), start_ms: 1_100, end_ms: 1_100 },
        ];
        assert!(has_usable_timestamps(&rnnt_points, 2_000));
    }
}
