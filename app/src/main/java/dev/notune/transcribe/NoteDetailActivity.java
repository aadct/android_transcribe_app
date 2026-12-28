package dev.notune.transcribe;

import android.content.ClipData;
import android.content.Intent;
import android.media.AudioAttributes;
import android.media.MediaPlayer;
import android.media.PlaybackParams;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.text.Layout;
import android.text.SpannableStringBuilder;
import android.text.Spanned;
import android.text.TextPaint;
import android.text.method.LinkMovementMethod;
import android.text.style.BackgroundColorSpan;
import android.text.style.ClickableSpan;
import android.text.style.ForegroundColorSpan;
import android.util.Log;
import android.view.MenuItem;
import android.view.MotionEvent;
import android.view.View;
import android.widget.EditText;
import android.widget.ImageButton;
import android.widget.PopupMenu;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.SeekBar;
import android.widget.TextView;
import android.widget.Toast;

import androidx.annotation.NonNull;
import androidx.appcompat.app.AppCompatActivity;
import androidx.core.content.FileProvider;

import com.google.android.material.appbar.MaterialToolbar;
import com.google.android.material.button.MaterialButton;
import com.google.android.material.color.MaterialColors;
import com.google.android.material.dialog.MaterialAlertDialogBuilder;

import java.io.File;
import java.util.List;

/**
 * Note detail screen with MediaPlayer playback, speed control, karaoke
 * word/segment highlighting, tap-to-seek, rename, re-transcribe, and
 * TXT/MD/SRT export via {@link FileProvider}.
 */
public class NoteDetailActivity extends AppCompatActivity implements RecorderNative.Listener {
    public static final String EXTRA_NOTE_ID = "note_id";
    private static final String TAG = "NoteDetailActivity";
    private static final float[] SPEEDS = { 1.0f, 1.25f, 1.5f, 2.0f };
    private static final String[] SPEED_LABELS = { "1x", "1.25x", "1.5x", "2x" };
    private static final long TICK_MS = 60L;
    private static final long USER_SCROLL_PAUSE_MS = 1500L;

    private String noteId;
    private NoteStore.NoteMeta currentMeta;
    private NoteStore.Transcript currentTranscript;

    private MaterialToolbar toolbar;
    private TextView metaLine;
    private TextView syncBadge;
    private View statusBanner;
    private ProgressBar statusProgress;
    private TextView statusMessage;
    private MaterialButton retranscribeBannerBtn;
    private MaterialButton retranscribeFooterBtn;

    private SeekBar seekBar;
    private TextView currentTimeText;
    private TextView totalTimeText;
    private ImageButton playPauseBtn;
    private MaterialButton speedBtn;

    private ScrollView transcriptScroll;
    private TextView transcriptView;

    private MediaPlayer mediaPlayer;
    private boolean playerReady = false;
    private int speedIndex = 0;
    private boolean userScrubbing = false;
    private long lastUserScrollMs = 0L;

    private SpannableStringBuilder transcriptSpannable;
    private long[] itemStartsMs = new long[0];
    private long[] itemEndsMs = new long[0];
    private int[] spanStarts = new int[0];
    private int[] spanEnds = new int[0];
    private int lastActiveIndex = -1;
    private BackgroundColorSpan activeBgSpan;
    private ForegroundColorSpan activeFgSpan;

    private final Handler handler = new Handler(Looper.getMainLooper());
    private final Runnable tickRunnable = new Runnable() {
        @Override
        public void run() {
            if (mediaPlayer != null && playerReady && mediaPlayer.isPlaying()) {
                int pos = mediaPlayer.getCurrentPosition();
                if (!userScrubbing) {
                    seekBar.setProgress(pos);
                    currentTimeText.setText(NoteFormatters.formatDurationMs(pos));
                }
                updateKaraokeHighlight(pos);
                handler.postDelayed(this, TICK_MS);
            }
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.activity_note_detail);

        noteId = getIntent().getStringExtra(EXTRA_NOTE_ID);
        if (!NoteStore.isValidNoteId(noteId)) {
            finish();
            return;
        }

        toolbar = findViewById(R.id.toolbar);
        toolbar.setNavigationOnClickListener(v -> finish());
        toolbar.setOnClickListener(v -> showRenameDialog());

        metaLine = findViewById(R.id.txt_detail_meta);
        syncBadge = findViewById(R.id.txt_detail_sync_badge);
        statusBanner = findViewById(R.id.detail_status_banner);
        statusProgress = findViewById(R.id.detail_status_progress);
        statusMessage = findViewById(R.id.txt_detail_status_msg);
        retranscribeBannerBtn = findViewById(R.id.btn_detail_retranscribe_banner);
        retranscribeFooterBtn = findViewById(R.id.btn_detail_retranscribe_footer);

        seekBar = findViewById(R.id.player_seekbar);
        currentTimeText = findViewById(R.id.txt_player_current);
        totalTimeText = findViewById(R.id.txt_player_total);
        playPauseBtn = findViewById(R.id.btn_player_play_pause);
        speedBtn = findViewById(R.id.btn_player_speed);

        transcriptScroll = findViewById(R.id.detail_transcript_scroll);
        transcriptView = findViewById(R.id.txt_detail_transcript);
        transcriptView.setMovementMethod(LinkMovementMethod.getInstance());

        int bgCol = MaterialColors.getColor(this,
                com.google.android.material.R.attr.colorPrimaryContainer, 0x336750A4);
        int fgCol = MaterialColors.getColor(this,
                com.google.android.material.R.attr.colorOnPrimaryContainer, 0xFF000000);
        activeBgSpan = new BackgroundColorSpan(bgCol);
        activeFgSpan = new ForegroundColorSpan(fgCol);

        transcriptScroll.setOnTouchListener((v, event) -> {
            if (event.getActionMasked() == MotionEvent.ACTION_MOVE
                    || event.getActionMasked() == MotionEvent.ACTION_DOWN) {
                lastUserScrollMs = System.currentTimeMillis();
            }
            return false;
        });

        findViewById(R.id.btn_detail_share).setOnClickListener(this::showExportMenu);
        findViewById(R.id.btn_detail_delete).setOnClickListener(v -> confirmDelete());
        findViewById(R.id.btn_player_back5).setOnClickListener(v -> seekRelative(-5000));
        findViewById(R.id.btn_player_fwd5).setOnClickListener(v -> seekRelative(5000));
        playPauseBtn.setOnClickListener(v -> togglePlayPause());
        speedBtn.setOnClickListener(v -> cycleSpeed());

        View.OnClickListener retranscribeClick = v -> {
            RecorderNative.INSTANCE.retranscribe(this, noteId);
            showTranscribingState();
        };
        retranscribeBannerBtn.setOnClickListener(retranscribeClick);
        retranscribeFooterBtn.setOnClickListener(retranscribeClick);

        seekBar.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override
            public void onProgressChanged(SeekBar bar, int progress, boolean fromUser) {
                if (fromUser) {
                    currentTimeText.setText(NoteFormatters.formatDurationMs(progress));
                    updateKaraokeHighlight(progress);
                }
            }

            @Override
            public void onStartTrackingTouch(SeekBar bar) {
                userScrubbing = true;
            }

            @Override
            public void onStopTrackingTouch(SeekBar bar) {
                userScrubbing = false;
                if (mediaPlayer != null && playerReady) {
                    try {
                        mediaPlayer.seekTo(bar.getProgress(), MediaPlayer.SEEK_CLOSEST);
                    } catch (IllegalStateException ignored) { }
                }
            }
        });

        RecorderNative.INSTANCE.init(this);
        loadNoteData();
        initMediaPlayer();
    }

    @Override
    protected void onResume() {
        super.onResume();
        RecorderNative.INSTANCE.setListener(this);
        loadNoteData();
        if (mediaPlayer != null && playerReady && mediaPlayer.isPlaying()) {
            handler.post(tickRunnable);
        }
    }

    @Override
    protected void onPause() {
        super.onPause();
        RecorderNative.INSTANCE.clearListener(this);
        handler.removeCallbacks(tickRunnable);
    }

    @Override
    protected void onStop() {
        super.onStop();
        handler.removeCallbacks(tickRunnable);
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        handler.removeCallbacks(tickRunnable);
        if (mediaPlayer != null) {
            try {
                mediaPlayer.release();
            } catch (Throwable ignored) { }
            mediaPlayer = null;
            playerReady = false;
        }
    }

    private void loadNoteData() {
        currentMeta = NoteStore.loadMeta(this, noteId);
        currentTranscript = NoteStore.loadTranscript(this, noteId);
        if (currentMeta == null) {
            return;
        }

        toolbar.setTitle(currentMeta.title);
        String metaSummary = NoteStore.formatDate(currentMeta.createdAtMs)
                + " · " + NoteFormatters.formatDurationMs(currentMeta.durationMs);
        if (currentMeta.model != null && !currentMeta.model.isEmpty()) {
            metaSummary += " · " + currentMeta.model;
        }
        metaLine.setText(metaSummary);
        long displayDurationMs = currentMeta.durationMs;
        if (displayDurationMs <= 0L && mediaPlayer != null && playerReady) {
            displayDurationMs = Math.max(0L, mediaPlayer.getDuration());
        }
        totalTimeText.setText(NoteFormatters.formatDurationMs(displayDurationMs));

        if ("transcribing".equals(currentMeta.status)
                || "recording".equals(currentMeta.status)
                || "paused".equals(currentMeta.status)) {
            showTranscribingState();
        } else if ("untranscribed".equals(currentMeta.status)) {
            statusBanner.setVisibility(View.VISIBLE);
            statusProgress.setVisibility(View.GONE);
            statusMessage.setText(R.string.note_untranscribed_hint);
            retranscribeBannerBtn.setVisibility(View.VISIBLE);
            retranscribeFooterBtn.setEnabled(true);
            retranscribeFooterBtn.setVisibility(View.VISIBLE);
        } else if ("error".equals(currentMeta.status)) {
            statusBanner.setVisibility(View.VISIBLE);
            statusProgress.setVisibility(View.GONE);
            String err = currentMeta.error != null ? currentMeta.error : "";
            statusMessage.setText(getString(R.string.note_error_hint, err));
            retranscribeBannerBtn.setVisibility(View.VISIBLE);
            retranscribeFooterBtn.setEnabled(true);
            retranscribeFooterBtn.setVisibility(View.VISIBLE);
        } else {
            statusBanner.setVisibility(View.GONE);
            retranscribeFooterBtn.setEnabled(true);
            retranscribeFooterBtn.setVisibility(View.VISIBLE);
        }

        bindTranscript();
    }

    private void showTranscribingState() {
        statusBanner.setVisibility(View.VISIBLE);
        statusProgress.setVisibility(View.VISIBLE);
        statusMessage.setText(R.string.recorder_status_finalizing);
        retranscribeBannerBtn.setVisibility(View.GONE);
        retranscribeFooterBtn.setEnabled(false);
        retranscribeFooterBtn.setVisibility(View.GONE);
        syncBadge.setText(R.string.recorder_status_finalizing);
    }

    private void bindTranscript() {
        clearHighlight();
        itemStartsMs = new long[0];
        itemEndsMs = new long[0];
        spanStarts = new int[0];
        spanEnds = new int[0];
        transcriptSpannable = null;

        if (currentTranscript == null) {
            syncBadge.setText(R.string.note_badge_no_sync);
            transcriptView.setText(R.string.note_no_transcript);
            return;
        }

        String gran = currentTranscript.granularity != null ? currentTranscript.granularity : "none";
        if ("word".equals(gran) && !currentTranscript.words.isEmpty()) {
            syncBadge.setText(R.string.note_badge_word_sync);
            buildSpannable(currentTranscript.words, false);
        } else if ("segment".equals(gran) && !currentTranscript.segments.isEmpty()) {
            syncBadge.setText(R.string.note_badge_segment_sync);
            buildSpannable(currentTranscript.segments, true);
        } else {
            syncBadge.setText(R.string.note_badge_no_sync);
            if (currentTranscript.text != null && !currentTranscript.text.trim().isEmpty()) {
                transcriptView.setText(currentTranscript.text.trim());
            } else {
                transcriptView.setText(R.string.note_empty_speech);
            }
        }
    }

    private void buildSpannable(List<NoteFormatters.Segment> items, boolean segmentMode) {
        int n = items.size();
        SpannableStringBuilder ssb = new SpannableStringBuilder();
        itemStartsMs = new long[n];
        itemEndsMs = new long[n];
        spanStarts = new int[n];
        spanEnds = new int[n];

        for (int i = 0; i < n; i++) {
            final NoteFormatters.Segment item = items.get(i);
            itemStartsMs[i] = item.startMs;
            itemEndsMs[i] = item.endMs;
            if (segmentMode) {
                if (i > 0) ssb.append("\n\n");
                int st = ssb.length();
                ssb.append("[").append(NoteFormatters.formatDurationMs(item.startMs)).append("] ");
                ssb.append(item.text);
                int en = ssb.length();
                spanStarts[i] = st;
                spanEnds[i] = en;
                final long targetMs = item.startMs;
                ssb.setSpan(new NoUnderlineClickSpan(targetMs), st, en, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
            } else {
                if (i > 0) ssb.append(' ');
                int st = ssb.length();
                ssb.append(item.text);
                int en = ssb.length();
                spanStarts[i] = st;
                spanEnds[i] = en;
                final long targetMs = item.startMs;
                ssb.setSpan(new NoUnderlineClickSpan(targetMs), st, en, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
            }
        }
        transcriptSpannable = ssb;
        transcriptView.setText(ssb);
    }

    private final class NoUnderlineClickSpan extends ClickableSpan {
        private final long seekMs;

        NoUnderlineClickSpan(long seekMs) {
            this.seekMs = seekMs;
        }

        @Override
        public void onClick(@NonNull View widget) {
            seekToAndPlay(seekMs);
        }

        @Override
        public void updateDrawState(@NonNull TextPaint ds) {
            ds.setUnderlineText(false);
            ds.setColor(transcriptView.getCurrentTextColor());
        }
    }

    private void initMediaPlayer() {
        File wav = NoteStore.audioFile(this, noteId);
        if (wav == null || !wav.isFile() || wav.length() <= 44L) {
            playPauseBtn.setEnabled(false);
            return;
        }
        try {
            mediaPlayer = new MediaPlayer();
            mediaPlayer.setAudioAttributes(new AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .build());
            mediaPlayer.setDataSource(wav.getAbsolutePath());
            mediaPlayer.setOnPreparedListener(mp -> {
                playerReady = true;
                int dur = mp.getDuration();
                seekBar.setMax(Math.max(dur, 1));
                totalTimeText.setText(NoteFormatters.formatDurationMs(dur));
                playPauseBtn.setEnabled(true);
            });
            mediaPlayer.setOnCompletionListener(mp -> {
                handler.removeCallbacks(tickRunnable);
                playPauseBtn.setImageResource(R.drawable.ic_play);
                playPauseBtn.setContentDescription(getString(R.string.player_play));
                int dur = mp.getDuration();
                seekBar.setProgress(dur);
                currentTimeText.setText(NoteFormatters.formatDurationMs(dur));
            });
            mediaPlayer.setOnErrorListener((mp, what, extra) -> {
                Log.w(TAG, "MediaPlayer error what=" + what + " extra=" + extra);
                handler.removeCallbacks(tickRunnable);
                playerReady = false;
                playPauseBtn.setEnabled(false);
                playPauseBtn.setImageResource(R.drawable.ic_play);
                playPauseBtn.setContentDescription(getString(R.string.player_play));
                return true;
            });
            mediaPlayer.prepareAsync();
        } catch (Exception e) {
            Log.e(TAG, "Failed to init MediaPlayer", e);
            playPauseBtn.setEnabled(false);
        }
    }

    private void togglePlayPause() {
        if (mediaPlayer == null || !playerReady) return;
        try {
            if (mediaPlayer.isPlaying()) {
                mediaPlayer.pause();
                handler.removeCallbacks(tickRunnable);
                playPauseBtn.setImageResource(R.drawable.ic_play);
                playPauseBtn.setContentDescription(getString(R.string.player_play));
            } else {
                mediaPlayer.start();
                if (speedIndex != 0) {
                    applySpeedSafely(SPEEDS[speedIndex]);
                }
                playPauseBtn.setImageResource(R.drawable.ic_pause);
                playPauseBtn.setContentDescription(getString(R.string.player_pause));
                handler.post(tickRunnable);
            }
        } catch (IllegalStateException e) {
            Log.w(TAG, "togglePlayPause failed", e);
        }
    }

    private void seekToAndPlay(long ms) {
        if (mediaPlayer == null || !playerReady) return;
        int clamped = (int) Math.max(0L, Math.min(ms, mediaPlayer.getDuration()));
        try {
            mediaPlayer.seekTo(clamped, MediaPlayer.SEEK_CLOSEST);
            seekBar.setProgress(clamped);
            currentTimeText.setText(NoteFormatters.formatDurationMs(clamped));
            updateKaraokeHighlight(clamped);
            if (!mediaPlayer.isPlaying()) {
                mediaPlayer.start();
                if (speedIndex != 0) {
                    applySpeedSafely(SPEEDS[speedIndex]);
                }
                playPauseBtn.setImageResource(R.drawable.ic_pause);
                playPauseBtn.setContentDescription(getString(R.string.player_pause));
                handler.post(tickRunnable);
            }
        } catch (IllegalStateException e) {
            Log.w(TAG, "seekToAndPlay failed", e);
        }
    }

    private void seekRelative(long deltaMs) {
        if (mediaPlayer == null || !playerReady) return;
        try {
            long target = mediaPlayer.getCurrentPosition() + deltaMs;
            int clamped = (int) Math.max(0L, Math.min(target, mediaPlayer.getDuration()));
            mediaPlayer.seekTo(clamped, MediaPlayer.SEEK_CLOSEST);
            seekBar.setProgress(clamped);
            currentTimeText.setText(NoteFormatters.formatDurationMs(clamped));
            updateKaraokeHighlight(clamped);
        } catch (IllegalStateException ignored) { }
    }

    private void cycleSpeed() {
        speedIndex = (speedIndex + 1) % SPEEDS.length;
        speedBtn.setText(SPEED_LABELS[speedIndex]);
        if (mediaPlayer != null && playerReady && mediaPlayer.isPlaying()) {
            applySpeedSafely(SPEEDS[speedIndex]);
        }
    }

    private void applySpeedSafely(float speed) {
        if (mediaPlayer == null || !playerReady || !mediaPlayer.isPlaying()) return;
        try {
            PlaybackParams params = mediaPlayer.getPlaybackParams();
            params.setSpeed(speed);
            mediaPlayer.setPlaybackParams(params);
        } catch (IllegalStateException | IllegalArgumentException e) {
            Log.w(TAG, "setPlaybackParams failed for speed " + speed, e);
        }
    }

    private void clearHighlight() {
        if (transcriptSpannable != null && lastActiveIndex >= 0) {
            transcriptSpannable.removeSpan(activeBgSpan);
            transcriptSpannable.removeSpan(activeFgSpan);
        }
        lastActiveIndex = -1;
    }

    private void updateKaraokeHighlight(long posMs) {
        if (transcriptSpannable == null || itemStartsMs.length == 0) return;
        int idx = NoteFormatters.findActiveItemIndex(itemStartsMs, itemEndsMs, posMs);
        if (idx == lastActiveIndex) return;

        transcriptSpannable.removeSpan(activeBgSpan);
        transcriptSpannable.removeSpan(activeFgSpan);
        lastActiveIndex = idx;

        if (idx >= 0 && idx < spanStarts.length) {
            int st = spanStarts[idx];
            int en = spanEnds[idx];
            transcriptSpannable.setSpan(activeBgSpan, st, en, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
            transcriptSpannable.setSpan(activeFgSpan, st, en, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);

            if (System.currentTimeMillis() - lastUserScrollMs > USER_SCROLL_PAUSE_MS) {
                Layout layout = transcriptView.getLayout();
                if (layout != null) {
                    int line = layout.getLineForOffset(st);
                    int lineTop = layout.getLineTop(line) + transcriptView.getTop();
                    int lineBottom = layout.getLineBottom(line) + transcriptView.getTop();
                    int scrollY = transcriptScroll.getScrollY();
                    int viewH = transcriptScroll.getHeight();
                    if (lineTop < scrollY || lineBottom > scrollY + viewH) {
                        int targetY = Math.max(0, lineTop - viewH / 3);
                        transcriptScroll.smoothScrollTo(0, targetY);
                    }
                }
            }
        }
    }

    private void showRenameDialog() {
        if (currentMeta == null) return;
        final EditText input = new EditText(this);
        input.setText(currentMeta.title);
        input.setSelection(currentMeta.title.length());
        int pad = (int) (16 * getResources().getDisplayMetrics().density);
        input.setPadding(pad, pad, pad, pad);

        new MaterialAlertDialogBuilder(this)
                .setTitle(R.string.note_rename_title)
                .setView(input)
                .setPositiveButton(android.R.string.ok, (d, w) -> {
                    String next = input.getText().toString().trim();
                    if (!next.isEmpty() && NoteStore.renameNote(this, noteId, next)) {
                        loadNoteData();
                    }
                })
                .setNegativeButton(android.R.string.cancel, null)
                .show();
    }

    private void showExportMenu(View anchor) {
        if (currentMeta == null || currentTranscript == null) {
            Toast.makeText(this, R.string.note_no_transcript, Toast.LENGTH_SHORT).show();
            return;
        }
        PopupMenu menu = new PopupMenu(this, anchor);
        menu.getMenu().add(0, 1, 0, R.string.note_export_txt);
        menu.getMenu().add(0, 2, 1, R.string.note_export_md);
        menu.getMenu().add(0, 3, 2, R.string.note_export_srt);
        menu.setOnMenuItemClickListener((MenuItem item) -> {
            String ext = item.getItemId() == 2 ? "md" : (item.getItemId() == 3 ? "srt" : "txt");
            shareFormat(ext);
            return true;
        });
        menu.show();
    }

    private void shareFormat(String ext) {
        if (currentMeta == null || currentTranscript == null) return;
        if ("srt".equals(ext) && currentTranscript.segments.isEmpty()) {
            Toast.makeText(this, R.string.note_srt_empty, Toast.LENGTH_SHORT).show();
            return;
        }
        try {
            File file = NoteStore.exportNoteToCache(this, currentMeta, currentTranscript, ext);
            Uri uri = FileProvider.getUriForFile(
                    this, getPackageName() + ".fileprovider", file);
            Intent send = new Intent(Intent.ACTION_SEND);
            send.setType("text/plain");
            send.putExtra(Intent.EXTRA_STREAM, uri);
            send.putExtra(Intent.EXTRA_SUBJECT, currentMeta.title);
            send.setClipData(ClipData.newRawUri(currentMeta.title, uri));
            send.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
            startActivity(Intent.createChooser(send, getString(R.string.note_share_chooser)));
        } catch (Exception e) {
            Log.e(TAG, "Export failed", e);
            Toast.makeText(this, R.string.note_export_failed, Toast.LENGTH_SHORT).show();
        }
    }

    private void confirmDelete() {
        String title = currentMeta != null ? currentMeta.title : noteId;
        new MaterialAlertDialogBuilder(this)
                .setTitle(R.string.note_delete_title)
                .setMessage(getString(R.string.note_delete_confirm, title))
                .setPositiveButton(R.string.note_delete_action, (d, w) -> {
                    NoteStore.deleteNote(this, noteId);
                    finish();
                })
                .setNegativeButton(android.R.string.cancel, null)
                .show();
    }

    // --- RecorderNative.Listener ---

    @Override
    public void onRecorderStatus(String status) {
        if (status != null && status.startsWith("Transcribing")) {
            showTranscribingState();
        }
    }

    @Override public void onRecorderLevel(float level) { }
    @Override public void onRecorderElapsed(long elapsedMs) { }

    @Override
    public void onRecorderDraft(String committed, String partial) { }

    @Override
    public void onRecorderFinalized(String finalizedId, String granularity) {
        if (noteId.equals(finalizedId)) {
            loadNoteData();
        }
    }

    @Override
    public void onRecorderError(String errNoteId, String error) {
        if (noteId.equals(errNoteId)) {
            loadNoteData();
            if (error != null && !error.isEmpty()) {
                Toast.makeText(this, ModelStore.displayStatus(this, error), Toast.LENGTH_LONG).show();
            }
        }
    }
}
