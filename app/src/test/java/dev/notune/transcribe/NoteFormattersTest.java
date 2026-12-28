package dev.notune.transcribe;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;

import org.junit.Test;

import java.util.Arrays;
import java.util.Collections;
import java.util.List;

public class NoteFormattersTest {
    @Test public void durationAndSrtTimeFormatting() {
        assertEquals("00:00", NoteFormatters.formatDurationMs(0L));
        assertEquals("01:05", NoteFormatters.formatDurationMs(65_000L));
        assertEquals("1:02:03", NoteFormatters.formatDurationMs(3_723_000L));
        assertEquals("00:00:00,500", NoteFormatters.formatSrtTime(500L));
        assertEquals("01:02:03,456", NoteFormatters.formatSrtTime(3_723_456L));
    }

    @Test public void sanitizeFileNameRemovesUnsafeChars() {
        assertEquals("note", NoteFormatters.sanitizeFileName(""));
        assertEquals("note", NoteFormatters.sanitizeFileName("///:::"));
        assertEquals("My_note_2026", NoteFormatters.sanitizeFileName("My/note:2026"));
        assertEquals("Заметка_1", NoteFormatters.sanitizeFileName("Заметка? 1".replace(" ", "")));
    }

    @Test public void formatTxtMdAndSrt() {
        List<NoteFormatters.Segment> segs = Arrays.asList(
                new NoteFormatters.Segment("First line.", 500L, 500L),
                new NoteFormatters.Segment("Second line.", 3_723_456L, 3_724_900L));

        assertEquals("Full text.\n", NoteFormatters.formatTxt("Full text.", segs));
        assertEquals("First line.\nSecond line.\n", NoteFormatters.formatTxt("", segs));

        String md = NoteFormatters.formatMd("Title", "2026-12-28 16:45", 3_725_000L, "segment", "", segs);
        assertTrue(md.startsWith("# Title\n"));
        assertTrue(md.contains("**[00:00]** First line."));
        assertTrue(md.contains("**[1:02:03]** Second line."));

        String srt = NoteFormatters.formatSrt(segs);
        assertTrue(srt.contains("1\n00:00:00,500 --> 00:00:00,700\nFirst line.\n"));
        assertTrue(srt.contains("2\n01:02:03,456 --> 01:02:04,900\nSecond line.\n"));
        assertEquals("", NoteFormatters.formatSrt(Collections.<NoteFormatters.Segment>emptyList()));
    }

    @Test public void findActiveItemIndexBinarySearch() {
        long[] starts = { 100L, 500L, 1_200L, 2_000L };
        long[] ends =   { 400L, 900L, 1_500L, 2_600L };

        assertEquals(-1, NoteFormatters.findActiveItemIndex(starts, ends, 50L));
        assertEquals(0, NoteFormatters.findActiveItemIndex(starts, ends, 100L));
        assertEquals(0, NoteFormatters.findActiveItemIndex(starts, ends, 400L));
        assertEquals(-1, NoteFormatters.findActiveItemIndex(starts, ends, 450L));
        assertEquals(1, NoteFormatters.findActiveItemIndex(starts, ends, 700L));
        assertEquals(3, NoteFormatters.findActiveItemIndex(starts, ends, 2_600L));
        assertEquals(-1, NoteFormatters.findActiveItemIndex(starts, ends, 2_601L));
        assertEquals(-1, NoteFormatters.findActiveItemIndex(new long[0], new long[0], 0L));
    }

    @Test public void findHighlightItemIndexHandlesPointTimestampsAndGaps() {
        // Zero-duration RNN-T point timestamps: hold until next word starts.
        long[] ptStarts = { 200L, 600L, 1_100L, 5_000L };
        long[] ptEnds =   { 200L, 600L, 1_100L, 5_000L };
        assertEquals(-1, NoteFormatters.findHighlightItemIndex(ptStarts, ptEnds, 100L, 1_200L));
        assertEquals(0, NoteFormatters.findHighlightItemIndex(ptStarts, ptEnds, 350L, 1_200L));
        assertEquals(1, NoteFormatters.findHighlightItemIndex(ptStarts, ptEnds, 900L, 1_200L));
        assertEquals(2, NoteFormatters.findHighlightItemIndex(ptStarts, ptEnds, 1_500L, 1_200L));
        assertEquals(-1, NoteFormatters.findHighlightItemIndex(ptStarts, ptEnds, 3_500L, 1_200L));
        assertEquals(3, NoteFormatters.findHighlightItemIndex(ptStarts, ptEnds, 5_800L, 1_200L));
        assertEquals(-1, NoteFormatters.findHighlightItemIndex(ptStarts, ptEnds, 7_000L, 1_200L));

        // Interval timestamps with short and long gaps.
        long[] starts = { 100L, 600L, 3_500L };
        long[] ends =   { 400L, 1_000L, 4_000L };
        assertEquals(0, NoteFormatters.findHighlightItemIndex(starts, ends, 500L, 1_200L));
        assertEquals(1, NoteFormatters.findHighlightItemIndex(starts, ends, 2_100L, 1_200L));
        assertEquals(-1, NoteFormatters.findHighlightItemIndex(starts, ends, 2_500L, 1_200L));
    }
}
