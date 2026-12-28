package dev.notune.transcribe;

import java.util.List;
import java.util.Locale;

/**
 * Pure Java formatting and timing helpers for Synced Notes.
 * Zero Android SDK imports so JUnit tests run directly on the JVM.
 */
final class NoteFormatters {
    private NoteFormatters() { }

    static final class Segment {
        final String text;
        final long startMs;
        final long endMs;

        Segment(String text, long startMs, long endMs) {
            this.text = text != null ? text : "";
            this.startMs = Math.max(0L, startMs);
            this.endMs = Math.max(this.startMs, endMs);
        }
    }

    static String formatDurationMs(long ms) {
        long safe = Math.max(0L, ms);
        long totalSecs = safe / 1000L;
        long secs = totalSecs % 60L;
        long totalMins = totalSecs / 60L;
        long mins = totalMins % 60L;
        long hours = totalMins / 60L;
        if (hours > 0L) {
            return String.format(Locale.ROOT, "%d:%02d:%02d", hours, mins, secs);
        }
        return String.format(Locale.ROOT, "%02d:%02d", mins, secs);
    }

    static String formatSrtTime(long ms) {
        long safe = Math.max(0L, ms);
        long totalSecs = safe / 1000L;
        long millis = safe % 1000L;
        long secs = totalSecs % 60L;
        long totalMins = totalSecs / 60L;
        long mins = totalMins % 60L;
        long hours = totalMins / 60L;
        return String.format(Locale.ROOT, "%02d:%02d:%02d,%03d", hours, mins, secs, millis);
    }

    static String sanitizeFileName(String title) {
        if (title == null) return "note";
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < title.length(); i++) {
            char c = title.charAt(i);
            if (c < 0x20 || c == '/' || c == '\\' || c == ':' || c == '*'
                    || c == '?' || c == '"' || c == '<' || c == '>' || c == '|') {
                sb.append('_');
            } else {
                sb.append(c);
            }
        }
        String cleaned = sb.toString().trim().replaceAll("_+", "_");
        while (cleaned.startsWith(".") || cleaned.startsWith("_")) {
            cleaned = cleaned.substring(1);
        }
        while (cleaned.endsWith(".") || cleaned.endsWith("_")) {
            cleaned = cleaned.substring(0, cleaned.length() - 1);
        }
        if (cleaned.length() > 64) {
            cleaned = cleaned.substring(0, 64).trim();
        }
        return cleaned.isEmpty() ? "note" : cleaned;
    }

    static String formatTxt(String fullText, List<Segment> segments) {
        String trimmed = fullText != null ? fullText.trim() : "";
        if (!trimmed.isEmpty()) {
            return trimmed + "\n";
        }
        if (segments == null || segments.isEmpty()) {
            return "";
        }
        StringBuilder sb = new StringBuilder();
        for (Segment seg : segments) {
            if (seg == null) continue;
            String t = seg.text.trim();
            if (t.isEmpty()) continue;
            if (sb.length() > 0) sb.append('\n');
            sb.append(t);
        }
        return sb.length() == 0 ? "" : sb.append('\n').toString();
    }

    static String formatMd(String title, String dateStr, long durationMs,
                           String granularity, String fullText, List<Segment> segments) {
        StringBuilder sb = new StringBuilder();
        sb.append("# ").append(title != null ? title.trim() : "Note").append("\n\n");
        sb.append("- **Date:** ").append(dateStr != null ? dateStr.trim() : "").append('\n');
        sb.append("- **Duration:** ").append(formatDurationMs(durationMs)).append('\n');
        sb.append("- **Sync:** ").append(granularity != null ? granularity : "none").append("\n\n");
        if (segments != null && !segments.isEmpty()) {
            int written = 0;
            for (Segment seg : segments) {
                if (seg == null) continue;
                String t = seg.text.trim();
                if (t.isEmpty()) continue;
                if (written > 0) sb.append('\n');
                sb.append("**[").append(formatDurationMs(seg.startMs)).append("]** ")
                        .append(t).append('\n');
                written++;
            }
            if (written > 0) return sb.toString();
        }
        String trimmed = fullText != null ? fullText.trim() : "";
        if (!trimmed.isEmpty()) {
            sb.append(trimmed).append('\n');
        }
        return sb.toString();
    }

    static String formatSrt(List<Segment> segments) {
        if (segments == null || segments.isEmpty()) return "";
        StringBuilder sb = new StringBuilder();
        int cue = 1;
        for (Segment seg : segments) {
            if (seg == null) continue;
            String t = seg.text.trim();
            if (t.isEmpty()) continue;
            long endMs = seg.endMs > seg.startMs ? seg.endMs : seg.startMs + 200L;
            if (cue > 1) sb.append('\n');
            sb.append(cue).append('\n');
            sb.append(formatSrtTime(seg.startMs))
                    .append(" --> ")
                    .append(formatSrtTime(endMs))
                    .append('\n');
            sb.append(t).append('\n');
            cue++;
        }
        return sb.toString();
    }

    /**
     * Binary search for the active timed item covering {@code posMs}.
     * Assumes {@code startsMs} is monotonic non-decreasing.
     * Returns index {@code >= 0}, or {@code -1} if {@code posMs} lies outside all items.
     */
    static int findActiveItemIndex(long[] startsMs, long[] endsMs, long posMs) {
        if (startsMs == null || endsMs == null) return -1;
        int n = Math.min(startsMs.length, endsMs.length);
        if (n == 0 || posMs < 0L) return -1;

        int lo = 0;
        int hi = n - 1;
        int candidate = -1;
        while (lo <= hi) {
            int mid = (lo + hi) >>> 1;
            if (startsMs[mid] <= posMs) {
                candidate = mid;
                lo = mid + 1;
            } else {
                hi = mid - 1;
            }
        }
        if (candidate < 0) return -1;
        if (posMs <= endsMs[candidate]) return candidate;
        return -1;
    }

    /**
     * Karaoke highlight lookup that handles both interval timestamps ({@code start < end})
     * and zero-duration point timestamps ({@code start == end}, common on RNN-T decoders),
     * while holding the just-spoken word across natural pauses up to {@code holdGapMs}.
     */
    static int findHighlightItemIndex(long[] startsMs, long[] endsMs, long posMs, long holdGapMs) {
        if (startsMs == null || endsMs == null) return -1;
        int n = Math.min(startsMs.length, endsMs.length);
        if (n == 0 || posMs < 0L) return -1;

        int lo = 0;
        int hi = n - 1;
        int candidate = -1;
        while (lo <= hi) {
            int mid = (lo + hi) >>> 1;
            if (startsMs[mid] <= posMs) {
                candidate = mid;
                lo = mid + 1;
            } else {
                hi = mid - 1;
            }
        }
        if (candidate < 0) return -1;
        if (posMs <= endsMs[candidate]) return candidate;

        long safeHold = Math.max(0L, holdGapMs);
        boolean pointTimestamp = endsMs[candidate] <= startsMs[candidate];
        if (pointTimestamp) {
            if (candidate + 1 < n) {
                // Hold a point-timestamped word until the next word starts (capped for long silences).
                long gapToNext = startsMs[candidate + 1] - startsMs[candidate];
                if (gapToNext <= Math.max(safeHold, 2500L) || posMs - startsMs[candidate] <= safeHold) {
                    return candidate;
                }
            } else if (posMs - startsMs[candidate] <= safeHold) {
                return candidate;
            }
            return -1;
        }

        if (posMs - endsMs[candidate] <= safeHold) {
            return candidate;
        }
        return -1;
    }
}
