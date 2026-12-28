package dev.notune.transcribe;

import android.content.Context;
import android.content.res.AssetManager;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;

import java.io.File;

/**
 * Single JNI facade for the Offline Recorder & Synced Notes native backend
 * ({@code src/recorder.rs}). Keeps a single {@code GlobalRef} across
 * {@link RecorderActivity} and {@link NoteDetailActivity} transitions and
 * delegates {@code getFilesDir()}/{@code getAssets()} to the application
 * {@link Context} so {@code engine::ensure_loaded_from_thread} never holds an
 * Activity reference.
 */
public final class RecorderNative {
    private static final String TAG = "RecorderNative";

    public interface Listener {
        void onRecorderStatus(String status);
        void onRecorderLevel(float level);
        void onRecorderElapsed(long elapsedMs);
        void onRecorderDraft(String committed, String partial);
        void onRecorderFinalized(String noteId, String granularity);
        void onRecorderError(String noteId, String error);
    }

    public static final RecorderNative INSTANCE = new RecorderNative();

    private static boolean nativeLoaded = false;

    static {
        try {
            System.loadLibrary("c++_shared");
            System.loadLibrary("android_transcribe_app");
            nativeLoaded = true;
        } catch (UnsatisfiedLinkError e) {
            Log.e(TAG, "Failed to load native libraries", e);
        }
    }

    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private volatile Context appContext;
    private volatile Listener listener;
    private boolean initialized = false;

    private RecorderNative() { }

    public synchronized void setListener(Listener l) {
        this.listener = l;
    }

    public synchronized void clearListener(Listener l) {
        if (this.listener == l) {
            this.listener = null;
        }
    }

    public synchronized void init(Context context) {
        this.appContext = context.getApplicationContext();
        if (!nativeLoaded || initialized) return;
        File dir = NoteStore.recordingsDir(this.appContext);
        if (!dir.exists()) {
            //noinspection ResultOfMethodCallIgnored
            dir.mkdirs();
        }
        try {
            initNative(this, dir.getAbsolutePath());
            initialized = true;
        } catch (Throwable t) {
            Log.e(TAG, "initNative failed", t);
        }
    }

    public boolean start(Context context, String noteId, String title, long createdAtMs) {
        init(context);
        if (!nativeLoaded) return false;
        try {
            return startRecording(this, noteId, title, createdAtMs);
        } catch (Throwable t) {
            Log.e(TAG, "startRecording failed", t);
            return false;
        }
    }

    public void pause() {
        if (!nativeLoaded) return;
        try {
            pauseRecording();
        } catch (Throwable t) {
            Log.e(TAG, "pauseRecording failed", t);
        }
    }

    public boolean resume() {
        if (!nativeLoaded) return false;
        try {
            return resumeRecording();
        } catch (Throwable t) {
            Log.e(TAG, "resumeRecording failed", t);
            return false;
        }
    }

    public void stop(boolean transcribeNow) {
        if (!nativeLoaded) return;
        try {
            stopRecording(transcribeNow);
        } catch (Throwable t) {
            Log.e(TAG, "stopRecording failed", t);
        }
    }

    public void cancel() {
        if (!nativeLoaded) return;
        try {
            cancelRecording();
        } catch (Throwable t) {
            Log.e(TAG, "cancelRecording failed", t);
        }
    }

    public void retranscribe(Context context, String noteId) {
        init(context);
        if (!nativeLoaded) return;
        File dir = NoteStore.recordingsDir(this.appContext);
        try {
            retranscribeNote(this, dir.getAbsolutePath(), noteId);
        } catch (Throwable t) {
            Log.e(TAG, "retranscribeNote failed", t);
        }
    }

    public boolean isActive() {
        if (!nativeLoaded) return false;
        try {
            return isRecordingActive();
        } catch (Throwable t) {
            return false;
        }
    }

    public String getActiveNoteId() {
        if (!nativeLoaded) return "";
        try {
            String id = activeNoteId();
            return id != null ? id : "";
        } catch (Throwable t) {
            return "";
        }
    }

    // --- Methods called by src/assets.rs & src/engine.rs via GlobalRef ---

    public File getFilesDir() {
        Context ctx = appContext;
        return ctx != null ? ctx.getFilesDir() : null;
    }

    public AssetManager getAssets() {
        Context ctx = appContext;
        return ctx != null ? ctx.getAssets() : null;
    }

    public void onStatusUpdate(String status) {
        onRecorderStatus(status);
    }

    // --- Callbacks invoked by src/recorder.rs via JNI ---

    public void onRecorderStatus(String status) {
        mainHandler.post(() -> {
            Listener l = listener;
            if (l != null) l.onRecorderStatus(status != null ? status : "");
        });
    }

    public void onRecorderLevel(float level) {
        mainHandler.post(() -> {
            Listener l = listener;
            if (l != null) l.onRecorderLevel(level);
        });
    }

    public void onRecorderElapsed(long elapsedMs) {
        mainHandler.post(() -> {
            Listener l = listener;
            if (l != null) l.onRecorderElapsed(elapsedMs);
        });
    }

    public void onRecorderDraft(String committed, String partial) {
        mainHandler.post(() -> {
            Listener l = listener;
            if (l != null) {
                l.onRecorderDraft(
                        committed != null ? committed : "",
                        partial != null ? partial : "");
            }
        });
    }

    public void onRecorderFinalized(String noteId, String granularity) {
        mainHandler.post(() -> {
            Listener l = listener;
            if (l != null) {
                l.onRecorderFinalized(
                        noteId != null ? noteId : "",
                        granularity != null ? granularity : "none");
            }
        });
    }

    public void onRecorderError(String noteId, String error) {
        mainHandler.post(() -> {
            Listener l = listener;
            if (l != null) {
                l.onRecorderError(
                        noteId != null ? noteId : "",
                        error != null ? error : "");
            }
        });
    }

    private static native void initNative(RecorderNative self, String recordingsRootDir);
    private static native boolean startRecording(RecorderNative self, String noteId, String title, long createdAtMs);
    private static native void pauseRecording();
    private static native boolean resumeRecording();
    private static native void stopRecording(boolean transcribeNow);
    private static native void cancelRecording();
    private static native void retranscribeNote(RecorderNative self, String recordingsRootDir, String noteId);
    private static native boolean isRecordingActive();
    private static native String activeNoteId();
}
