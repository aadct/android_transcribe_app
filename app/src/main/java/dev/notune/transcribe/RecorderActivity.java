package dev.notune.transcribe;

import android.Manifest;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.os.Bundle;
import android.text.Editable;
import android.text.TextWatcher;
import android.view.LayoutInflater;
import android.view.View;
import android.view.WindowManager;
import android.widget.ImageButton;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.widget.Toast;

import androidx.annotation.NonNull;
import androidx.appcompat.app.AppCompatActivity;

import com.google.android.material.appbar.MaterialToolbar;
import com.google.android.material.button.MaterialButton;
import com.google.android.material.dialog.MaterialAlertDialogBuilder;
import com.google.android.material.textfield.TextInputEditText;

import java.io.File;
import java.util.List;

/**
 * 1-tap offline voice recorder with live draft preview and searchable notes list.
 */
public class RecorderActivity extends AppCompatActivity implements RecorderNative.Listener {
    private static final int REQ_RECORD_AUDIO = 201;

    private TextView statusText;
    private TextView timerText;
    private MicLevelView micLevelView;
    private MaterialButton primaryButton;
    private MaterialButton pauseResumeButton;
    private MaterialButton cancelButton;
    private View secondaryControls;
    private View draftBox;
    private TextView draftText;
    private TextView noModelHint;
    private TextInputEditText searchInput;
    private LinearLayout notesList;
    private TextView emptyText;

    private final AudioFocusPauser audioPauser = new AudioFocusPauser();
    private boolean pauseAudioActive = false;
    private boolean isPaused = false;
    private static final long PRIMARY_DEBOUNCE_MS = 400L;
    private boolean pendingStartAfterPermission = false;
    private long lastPrimaryClickMs = 0L;
    private String draftCommitted = "";
    private String draftPartial = "";
    private String currentQuery = "";
    private String activeNoteId = "";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.activity_recorder);

        MaterialToolbar toolbar = findViewById(R.id.toolbar);
        toolbar.setNavigationOnClickListener(v -> finish());

        statusText = findViewById(R.id.txt_recorder_status);
        timerText = findViewById(R.id.txt_recorder_timer);
        micLevelView = findViewById(R.id.recorder_mic_level);
        primaryButton = findViewById(R.id.btn_recorder_primary);
        pauseResumeButton = findViewById(R.id.btn_recorder_pause_resume);
        cancelButton = findViewById(R.id.btn_recorder_cancel);
        secondaryControls = findViewById(R.id.recorder_secondary_controls);
        draftBox = findViewById(R.id.recorder_draft_box);
        draftText = findViewById(R.id.txt_recorder_draft);
        noModelHint = findViewById(R.id.txt_recorder_no_model);
        searchInput = findViewById(R.id.input_notes_search);
        notesList = findViewById(R.id.notes_list);
        emptyText = findViewById(R.id.txt_notes_empty);

        primaryButton.setOnClickListener(v -> {
            long now = android.os.SystemClock.elapsedRealtime();
            if (now - lastPrimaryClickMs < PRIMARY_DEBOUNCE_MS) {
                return;
            }
            lastPrimaryClickMs = now;
            if (RecorderNative.INSTANCE.isActive()) {
                stopAndOpenDetail();
            } else {
                startWithPermissionCheck();
            }
        });

        pauseResumeButton.setOnClickListener(v -> {
            if (!RecorderNative.INSTANCE.isActive()) return;
            if (isPaused) {
                requestFocusIfEnabled();
                if (RecorderNative.INSTANCE.resume()) {
                    isPaused = false;
                    updateRecorderControls(true, false);
                }
            } else {
                RecorderNative.INSTANCE.pause();
                releaseFocusIfActive();
                isPaused = true;
                updateRecorderControls(true, true);
            }
        });

        cancelButton.setOnClickListener(v -> {
            RecorderNative.INSTANCE.cancel();
            releaseFocusIfActive();
            isPaused = false;
            activeNoteId = "";
            draftCommitted = "";
            draftPartial = "";
            timerText.setText(NoteFormatters.formatDurationMs(0L));
            micLevelView.setLevel(0f);
            updateRecorderControls(false, false);
            reloadNotes();
        });

        searchInput.addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence s, int start, int count, int after) { }
            @Override public void onTextChanged(CharSequence s, int start, int before, int count) { }
            @Override
            public void afterTextChanged(Editable s) {
                currentQuery = s != null ? s.toString() : "";
                reloadNotes();
            }
        });

        RecorderNative.INSTANCE.init(this);
        syncUiWithNativeState();
    }

    @Override
    protected void onResume() {
        super.onResume();
        RecorderNative.INSTANCE.setListener(this);
        updateNoModelHint();
        syncUiWithNativeState();
        reloadNotes();
    }

    @Override
    protected void onPause() {
        super.onPause();
        RecorderNative.INSTANCE.clearListener(this);
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        if (isFinishing() && RecorderNative.INSTANCE.isActive()) {
            // Save a valid WAV + untranscribed meta.json rather than leaving an incomplete file.
            RecorderNative.INSTANCE.stop(false);
            releaseFocusIfActive();
        }
    }

    private void syncUiWithNativeState() {
        boolean active = RecorderNative.INSTANCE.isActive();
        if (active) {
            activeNoteId = RecorderNative.INSTANCE.getActiveNoteId();
        } else {
            isPaused = false;
            activeNoteId = "";
        }
        updateRecorderControls(active, active && isPaused);
    }

    private void updateNoModelHint() {
        boolean hasModel = ModelStore.hasAnyModel(this);
        noModelHint.setVisibility(hasModel ? View.GONE : View.VISIBLE);
    }

    private void startWithPermissionCheck() {
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO)
                != PackageManager.PERMISSION_GRANTED) {
            pendingStartAfterPermission = true;
            requestPermissions(new String[]{Manifest.permission.RECORD_AUDIO}, REQ_RECORD_AUDIO);
            return;
        }
        beginRecording();
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, @NonNull String[] permissions,
                                           @NonNull int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (requestCode == REQ_RECORD_AUDIO && pendingStartAfterPermission) {
            pendingStartAfterPermission = false;
            if (grantResults.length > 0 && grantResults[0] == PackageManager.PERMISSION_GRANTED) {
                beginRecording();
            } else {
                Toast.makeText(this, R.string.recorder_need_mic, Toast.LENGTH_LONG).show();
            }
        }
    }

    private void beginRecording() {
        long nowMs = System.currentTimeMillis();
        String noteId = NoteStore.generateNoteId(nowMs);
        String title = NoteStore.defaultTitle(nowMs);
        draftCommitted = "";
        draftPartial = "";
        draftText.setText("");
        timerText.setText(NoteFormatters.formatDurationMs(0L));
        micLevelView.setLevel(0f);
        isPaused = false;

        requestFocusIfEnabled();
        if (RecorderNative.INSTANCE.start(this, noteId, title, nowMs)) {
            activeNoteId = noteId;
            updateRecorderControls(true, false);
            reloadNotes();
        } else {
            releaseFocusIfActive();
            Toast.makeText(this, R.string.recorder_start_failed, Toast.LENGTH_SHORT).show();
        }
    }

    private void stopAndOpenDetail() {
        String noteId = activeNoteId;
        if (noteId == null || noteId.isEmpty()) {
            noteId = RecorderNative.INSTANCE.getActiveNoteId();
        }
        RecorderNative.INSTANCE.stop(true);
        releaseFocusIfActive();
        isPaused = false;
        micLevelView.setLevel(0f);
        updateRecorderControls(false, false);

        if (noteId != null && !noteId.isEmpty()) {
            Intent intent = new Intent(this, NoteDetailActivity.class);
            intent.putExtra(NoteDetailActivity.EXTRA_NOTE_ID, noteId);
            startActivity(intent);
        } else {
            reloadNotes();
        }
    }

    private void updateRecorderControls(boolean active, boolean paused) {
        if (active && !paused) {
            getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        } else {
            getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        }

        if (active) {
            primaryButton.setText(R.string.recorder_stop);
            primaryButton.setIconResource(R.drawable.ic_stop);
            secondaryControls.setVisibility(View.VISIBLE);
            draftBox.setVisibility(View.VISIBLE);
            if (paused) {
                statusText.setText(R.string.recorder_status_paused);
                pauseResumeButton.setText(R.string.recorder_resume);
                pauseResumeButton.setIconResource(R.drawable.ic_play);
                micLevelView.setLevel(0f);
            } else {
                statusText.setText(R.string.recorder_status_recording);
                pauseResumeButton.setText(R.string.recorder_pause);
                pauseResumeButton.setIconResource(R.drawable.ic_pause);
            }
        } else {
            primaryButton.setText(R.string.recorder_start);
            primaryButton.setIconResource(R.drawable.ic_mic);
            secondaryControls.setVisibility(View.GONE);
            draftBox.setVisibility(View.GONE);
            statusText.setText(R.string.recorder_status_idle);
        }
    }

    private void requestFocusIfEnabled() {
        if (new File(getFilesDir(), "pause_audio").exists()) {
            audioPauser.request(this);
            pauseAudioActive = true;
        }
    }

    private void releaseFocusIfActive() {
        if (pauseAudioActive) {
            audioPauser.abandon(this);
            pauseAudioActive = false;
        }
    }

    private void reloadNotes() {
        List<NoteStore.NoteMeta> all = NoteStore.listNotes(this);
        notesList.removeAllViews();
        LayoutInflater inflater = LayoutInflater.from(this);
        int shown = 0;

        for (NoteStore.NoteMeta meta : all) {
            if (!NoteStore.matchesQuery(meta, NoteStore.noteDir(this, meta.id), currentQuery)) {
                continue;
            }
            View row = inflater.inflate(R.layout.item_note, notesList, false);
            TextView titleView = row.findViewById(R.id.txt_note_title);
            TextView metaView = row.findViewById(R.id.txt_note_meta);
            TextView badgeView = row.findViewById(R.id.txt_note_badge);
            TextView previewView = row.findViewById(R.id.txt_note_preview);
            ImageButton deleteBtn = row.findViewById(R.id.btn_note_delete);

            titleView.setText(meta.title);
            metaView.setText(NoteStore.formatDate(meta.createdAtMs)
                    + " · " + NoteFormatters.formatDurationMs(meta.durationMs));
            badgeView.setText(badgeLabelFor(meta));

            if (meta.preview != null && !meta.preview.isEmpty()) {
                previewView.setText(meta.preview);
                previewView.setVisibility(View.VISIBLE);
            } else {
                previewView.setVisibility(View.GONE);
            }

            final String noteId = meta.id;
            final String noteTitle = meta.title;
            row.setOnClickListener(v -> {
                Intent intent = new Intent(RecorderActivity.this, NoteDetailActivity.class);
                intent.putExtra(NoteDetailActivity.EXTRA_NOTE_ID, noteId);
                startActivity(intent);
            });
            deleteBtn.setOnClickListener(v -> confirmDelete(noteId, noteTitle));
            notesList.addView(row);
            shown++;
        }

        emptyText.setVisibility(shown == 0 ? View.VISIBLE : View.GONE);
        if (shown == 0) {
            emptyText.setText(currentQuery.trim().isEmpty()
                    ? R.string.recorder_empty_notes
                    : R.string.recorder_no_search_results);
        }
    }

    private String badgeLabelFor(NoteStore.NoteMeta meta) {
        if ("recording".equals(meta.status)) return getString(R.string.recorder_status_recording);
        if ("paused".equals(meta.status)) return getString(R.string.recorder_status_paused);
        if ("transcribing".equals(meta.status)) return getString(R.string.recorder_status_finalizing);
        if ("untranscribed".equals(meta.status)) return getString(R.string.note_status_untranscribed);
        if ("error".equals(meta.status)) return getString(R.string.note_status_error);
        if ("word".equals(meta.granularity)) return getString(R.string.note_badge_word_sync);
        if ("segment".equals(meta.granularity)) return getString(R.string.note_badge_segment_sync);
        return getString(R.string.note_badge_no_sync);
    }

    private void confirmDelete(String noteId, String title) {
        new MaterialAlertDialogBuilder(this)
                .setTitle(R.string.note_delete_title)
                .setMessage(getString(R.string.note_delete_confirm, title))
                .setPositiveButton(R.string.note_delete_action, (d, w) -> {
                    NoteStore.deleteNote(this, noteId);
                    reloadNotes();
                })
                .setNegativeButton(android.R.string.cancel, null)
                .show();
    }

    // --- RecorderNative.Listener ---

    @Override
    public void onRecorderStatus(String status) {
        if ("Recording".equals(status)) {
            statusText.setText(R.string.recorder_status_recording);
        } else if ("Paused".equals(status)) {
            statusText.setText(R.string.recorder_status_paused);
        } else if (status != null && status.startsWith("Transcribing")) {
            statusText.setText(R.string.recorder_status_finalizing);
        } else if (ModelStore.NO_MODEL_STATUS.equals(status)) {
            statusText.setText(R.string.note_status_untranscribed);
            updateNoModelHint();
        } else if (!RecorderNative.INSTANCE.isActive()) {
            statusText.setText(R.string.recorder_status_idle);
        }
    }

    @Override
    public void onRecorderLevel(float level) {
        if (RecorderNative.INSTANCE.isActive() && !isPaused) {
            micLevelView.setLevel(level);
        }
    }

    @Override
    public void onRecorderElapsed(long elapsedMs) {
        if (RecorderNative.INSTANCE.isActive()) {
            timerText.setText(NoteFormatters.formatDurationMs(elapsedMs));
        }
    }

    @Override
    public void onRecorderDraft(String committed, String partial) {
        if (!RecorderNative.INSTANCE.isActive()) return;
        draftCommitted = committed;
        draftPartial = partial;
        StringBuilder sb = new StringBuilder(draftCommitted);
        if (!draftPartial.isEmpty()) {
            if (sb.length() > 0) sb.append(' ');
            sb.append(draftPartial);
        }
        draftText.setText(sb.toString());
    }

    @Override
    public void onRecorderFinalized(String noteId, String granularity) {
        reloadNotes();
    }

    @Override
    public void onRecorderError(String noteId, String error) {
        reloadNotes();
        if (error != null && !error.isEmpty()) {
            Toast.makeText(this, ModelStore.displayStatus(this, error), Toast.LENGTH_LONG).show();
        }
    }
}
