package dev.notune.transcribe;

import android.content.Context;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import java.text.SimpleDateFormat;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.Date;
import java.util.List;
import java.util.Locale;

/**
 * Local filesystem + {@code org.json} store for Offline Recorder notes under
 * {@code <filesDir>/recordings/<noteId>/}.
 */
final class NoteStore {
    private static final SecureRandom RNG = new SecureRandom();

    private NoteStore() { }

    static final class NoteMeta {
        final String id;
        final String title;
        final long createdAtMs;
        final long durationMs;
        final String status;
        final String granularity;
        final String model;
        final String preview;
        final int wordCount;
        final int segmentCount;
        final String error;

        NoteMeta(String id, String title, long createdAtMs, long durationMs,
                 String status, String granularity, String model, String preview,
                 int wordCount, int segmentCount, String error) {
            this.id = id;
            this.title = title;
            this.createdAtMs = createdAtMs;
            this.durationMs = durationMs;
            this.status = status;
            this.granularity = granularity;
            this.model = model;
            this.preview = preview;
            this.wordCount = wordCount;
            this.segmentCount = segmentCount;
            this.error = error;
        }
    }

    static final class Transcript {
        final String granularity;
        final long durationMs;
        final String model;
        final String text;
        final List<NoteFormatters.Segment> words;
        final List<NoteFormatters.Segment> segments;

        Transcript(String granularity, long durationMs, String model, String text,
                   List<NoteFormatters.Segment> words,
                   List<NoteFormatters.Segment> segments) {
            this.granularity = granularity;
            this.durationMs = durationMs;
            this.model = model;
            this.text = text;
            this.words = words;
            this.segments = segments;
        }
    }

    static File recordingsDir(Context ctx) {
        return new File(ctx.getFilesDir(), "recordings");
    }

    static File noteDir(Context ctx, String noteId) {
        if (!isValidNoteId(noteId)) return null;
        return new File(recordingsDir(ctx), noteId);
    }

    static File audioFile(Context ctx, String noteId) {
        File dir = noteDir(ctx, noteId);
        return dir != null ? new File(dir, "audio.wav") : null;
    }

    static boolean isValidNoteId(String id) {
        if (id == null || id.isEmpty() || id.length() > 64) return false;
        for (int i = 0; i < id.length(); i++) {
            char c = id.charAt(i);
            boolean ok = (c >= 'A' && c <= 'Z')
                    || (c >= 'a' && c <= 'z')
                    || (c >= '0' && c <= '9')
                    || c == '_' || c == '-';
            if (!ok) return false;
        }
        return true;
    }

    static String generateNoteId(long nowMs) {
        SimpleDateFormat fmt = new SimpleDateFormat("yyyyMMdd_HHmmss", Locale.ROOT);
        int rand = RNG.nextInt(0x10000);
        return String.format(Locale.ROOT, "rec_%s_%04x", fmt.format(new Date(nowMs)), rand);
    }

    static String defaultTitle(long nowMs) {
        SimpleDateFormat fmt = new SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.getDefault());
        return fmt.format(new Date(nowMs));
    }

    static String formatDate(long createdAtMs) {
        if (createdAtMs <= 0L) return "";
        SimpleDateFormat fmt = new SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.getDefault());
        return fmt.format(new Date(createdAtMs));
    }

    static List<NoteMeta> listNotes(Context ctx) {
        File root = recordingsDir(ctx);
        File[] dirs = root.listFiles();
        List<NoteMeta> notes = new ArrayList<>();
        if (dirs == null) return notes;

        for (File dir : dirs) {
            if (!dir.isDirectory() || !isValidNoteId(dir.getName())) continue;
            NoteMeta meta = readMetaFile(dir);
            if (meta != null) {
                notes.add(meta);
            }
        }
        Collections.sort(notes, new Comparator<NoteMeta>() {
            @Override
            public int compare(NoteMeta a, NoteMeta b) {
                return Long.compare(b.createdAtMs, a.createdAtMs);
            }
        });
        return notes;
    }

    static NoteMeta loadMeta(Context ctx, String noteId) {
        File dir = noteDir(ctx, noteId);
        if (dir == null || !dir.isDirectory()) return null;
        return readMetaFile(dir);
    }

    private static NoteMeta readMetaFile(File dir) {
        File metaFile = new File(dir, "meta.json");
        if (metaFile.isFile()) {
            try {
                String raw = readAllUtf8(metaFile);
                JSONObject o = new JSONObject(raw);
                String err = o.isNull("error") ? null : o.optString("error", null);
                return new NoteMeta(
                        o.optString("id", dir.getName()),
                        o.optString("title", dir.getName()),
                        o.optLong("created_at_ms", dir.lastModified()),
                        o.optLong("duration_ms", 0L),
                        o.optString("status", "untranscribed"),
                        o.optString("granularity", "none"),
                        o.optString("model", ""),
                        o.optString("preview", ""),
                        o.optInt("word_count", 0),
                        o.optInt("segment_count", 0),
                        err);
            } catch (Exception ignored) {
                // Fall through to WAV recovery entry below.
            }
        }
        File wav = new File(dir, "audio.wav");
        if (wav.isFile()) {
            long bytes = Math.max(0L, wav.length() - 44L);
            long durationMs = (bytes / 2L) * 1000L / 16000L;
            return new NoteMeta(
                    dir.getName(),
                    defaultTitle(dir.lastModified()),
                    dir.lastModified(),
                    durationMs,
                    "untranscribed",
                    "none",
                    "",
                    "",
                    0,
                    0,
                    null);
        }
        return null;
    }

    static Transcript loadTranscript(Context ctx, String noteId) {
        File dir = noteDir(ctx, noteId);
        if (dir == null) return null;
        File tf = new File(dir, "transcript.json");
        if (!tf.isFile()) return null;
        try {
            String raw = readAllUtf8(tf);
            JSONObject o = new JSONObject(raw);
            List<NoteFormatters.Segment> words = parseItems(o.optJSONArray("words"));
            List<NoteFormatters.Segment> segments = parseItems(o.optJSONArray("segments"));
            return new Transcript(
                    o.optString("granularity", "none"),
                    o.optLong("duration_ms", 0L),
                    o.optString("model", ""),
                    o.optString("text", ""),
                    words,
                    segments);
        } catch (Exception e) {
            return null;
        }
    }

    private static List<NoteFormatters.Segment> parseItems(JSONArray arr) {
        List<NoteFormatters.Segment> out = new ArrayList<>();
        if (arr == null) return out;
        for (int i = 0; i < arr.length(); i++) {
            JSONObject item = arr.optJSONObject(i);
            if (item == null) continue;
            String text = item.optString("text", "");
            if (text.trim().isEmpty()) continue;
            long start = item.optLong("start_ms", 0L);
            long end = item.optLong("end_ms", start);
            out.add(new NoteFormatters.Segment(text, start, end));
        }
        return out;
    }

    static boolean matchesQuery(NoteMeta meta, File dir, String rawQuery) {
        if (rawQuery == null) return true;
        String q = rawQuery.trim().toLowerCase(Locale.ROOT);
        if (q.isEmpty()) return true;
        if (meta.title != null && meta.title.toLowerCase(Locale.ROOT).contains(q)) return true;
        if (meta.preview != null && meta.preview.toLowerCase(Locale.ROOT).contains(q)) return true;
        if (dir == null) return false;
        File tf = new File(dir, "transcript.json");
        if (!tf.isFile()) return false;
        try {
            JSONObject o = new JSONObject(readAllUtf8(tf));
            String text = o.optString("text", "");
            return text.toLowerCase(Locale.ROOT).contains(q);
        } catch (Exception e) {
            return false;
        }
    }

    static boolean renameNote(Context ctx, String noteId, String newTitle) {
        if (!isValidNoteId(noteId) || newTitle == null) return false;
        String trimmed = newTitle.trim();
        if (trimmed.isEmpty()) return false;
        File dir = noteDir(ctx, noteId);
        NoteMeta old = loadMeta(ctx, noteId);
        if (dir == null || old == null) return false;
        try {
            JSONObject o = new JSONObject();
            o.put("id", old.id);
            o.put("title", trimmed);
            o.put("created_at_ms", old.createdAtMs);
            o.put("duration_ms", old.durationMs);
            o.put("status", old.status);
            o.put("granularity", old.granularity);
            o.put("model", old.model);
            o.put("preview", old.preview);
            o.put("word_count", old.wordCount);
            o.put("segment_count", old.segmentCount);
            if (old.error != null) {
                o.put("error", old.error);
            } else {
                o.put("error", JSONObject.NULL);
            }
            writeFileAtomic(new File(dir, "meta.json"), o.toString());
            return true;
        } catch (Exception e) {
            return false;
        }
    }

    static void deleteNote(Context ctx, String noteId) {
        File dir = noteDir(ctx, noteId);
        if (dir == null || !dir.exists()) return;
        deleteRecursive(dir);
    }

    static File exportNoteToCache(Context ctx, NoteMeta meta, Transcript transcript, String ext)
            throws IOException {
        File exportsDir = new File(ctx.getCacheDir(), "exports");
        if (!exportsDir.exists() && !exportsDir.mkdirs()) {
            throw new IOException("failed to create exports dir");
        }
        String safeBase = NoteFormatters.sanitizeFileName(meta.title);
        String content;
        if ("md".equals(ext)) {
            content = NoteFormatters.formatMd(
                    meta.title,
                    formatDate(meta.createdAtMs),
                    transcript.durationMs > 0L ? transcript.durationMs : meta.durationMs,
                    transcript.granularity,
                    transcript.text,
                    transcript.segments);
        } else if ("srt".equals(ext)) {
            content = NoteFormatters.formatSrt(transcript.segments);
        } else {
            content = NoteFormatters.formatTxt(transcript.text, transcript.segments);
        }
        File outFile = new File(exportsDir, safeBase + "." + ext);
        try (FileOutputStream fos = new FileOutputStream(outFile, false)) {
            fos.write(content.getBytes(StandardCharsets.UTF_8));
            fos.flush();
        }
        return outFile;
    }

    private static void writeFileAtomic(File target, String contents) throws IOException {
        File tmp = new File(target.getParentFile(), target.getName() + ".tmp");
        try (FileOutputStream fos = new FileOutputStream(tmp, false)) {
            fos.write(contents.getBytes(StandardCharsets.UTF_8));
            fos.flush();
            fos.getFD().sync();
        }
        if (!tmp.renameTo(target)) {
            if (target.exists() && !target.delete()) {
                throw new IOException("cannot replace " + target.getName());
            }
            if (!tmp.renameTo(target)) {
                throw new IOException("cannot rename " + tmp.getName());
            }
        }
    }

    private static String readAllUtf8(File file) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buf = new byte[4096];
        try (FileInputStream fis = new FileInputStream(file)) {
            int n;
            while ((n = fis.read(buf)) >= 0) {
                out.write(buf, 0, n);
            }
        }
        return new String(out.toByteArray(), StandardCharsets.UTF_8);
    }

    private static void deleteRecursive(File f) {
        if (f.isDirectory()) {
            File[] children = f.listFiles();
            if (children != null) {
                for (File c : children) {
                    deleteRecursive(c);
                }
            }
        }
        //noinspection ResultOfMethodCallIgnored
        f.delete();
    }
}
