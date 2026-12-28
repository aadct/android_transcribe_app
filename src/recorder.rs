//! Native backend for Offline Recorder & Synced Notes (`RecorderNative`).
//!
//! Architecture:
//! - Real-time `cpal` input callback ONLY pushes captured `f32` chunks to a
//!   bounded/shared queue and computes throttled RMS levels (no file I/O, no
//!   model inference in the audio callback).
//! - A dedicated WAV writer thread drains audio, writes 16 kHz mono 16-bit PCM
//!   samples to `audio.wav`, updates RIFF/data sizes periodically, reports
//!   elapsed recording time, and feeds chunks non-blockingly to a live-draft
//!   worker thread.
//! - On stop (with `transcribe_now = true`) or `retranscribeNote`, a detached
//!   thread runs the final chunked timestamped pass (`transcribe-cpp 0.6.0`
//!   word/token/segment timestamps, with adaptive energy-VAD fallback) and
//!   writes `transcript.json` + `meta.json` atomically so exiting the UI never
//!   corrupts a note.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use jni::objects::{GlobalRef, JClass, JObject, JString};
use jni::sys::{jboolean, jlong, jstring, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;
use once_cell::sync::Lazy;

use crate::audio;
use crate::endpoint;
use crate::engine;
use crate::recorder_core::{
    self, NoteMeta, RawSegment, RawToken, RawWord, TimedItem, TranscriptData, BITS_PER_SAMPLE,
    CHANNELS, SAMPLE_RATE,
};
use crate::voice_session::SendStream;

const SR_USIZE: usize = SAMPLE_RATE as usize;
/// Windowing constants mirrored from `src/subtitle.rs` for live draft preview.
const DRAFT_TICK_SAMPLES: usize = 11_200; // ~0.7 s
const DRAFT_FINALIZE_SILENCE_SAMPLES: usize = 11_200; // ~0.7 s
const DRAFT_MAX_SEGMENT_SAMPLES: usize = 6 * SR_USIZE;
const DRAFT_PREROLL_SAMPLES: usize = 6_400; // ~0.4 s
const DRAFT_SPEECH_RMS: f32 = 0.004;
const DRAFT_MIN_SEGMENT_SAMPLES: usize = 4_000; // ~0.25 s

struct ActiveSession {
    note_id: String,
    title: String,
    created_at_ms: u64,
    note_dir: PathBuf,
    wav_path: PathBuf,
    paused: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    cancel_flag: Arc<AtomicBool>,
    draft_cancel: Arc<AtomicBool>,
    pcm_queue: Arc<Mutex<Vec<f32>>>,
    total_samples: Arc<AtomicU64>,
    stream: Option<SendStream>,
    writer_handle: Option<JoinHandle<()>>,
    draft_handle: Option<JoinHandle<()>>,
}

struct RecorderGlobal {
    jvm: Option<Arc<jni::JavaVM>>,
    target_ref: Option<GlobalRef>,
    root_dir: Option<PathBuf>,
    active: Option<ActiveSession>,
    finalizing_notes: HashSet<String>,
}

static STATE: Lazy<Mutex<RecorderGlobal>> = Lazy::new(|| {
    Mutex::new(RecorderGlobal {
        jvm: None,
        target_ref: None,
        root_dir: None,
        active: None,
        finalizing_notes: HashSet::new(),
    })
});

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn try_begin_finalizing(note_id: &str) -> bool {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    g.finalizing_notes.insert(note_id.to_string())
}

struct FinalizingGuard(String);

impl Drop for FinalizingGuard {
    fn drop(&mut self) {
        let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
        g.finalizing_notes.remove(&self.0);
    }
}

fn jstring_to_string(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(Into::into).unwrap_or_default()
}

fn call_string(env: &mut JNIEnv, obj: &JObject, method: &str, value: &str) {
    if let Ok(jval) = env.new_string(value) {
        let _ = env.call_method(obj, method, "(Ljava/lang/String;)V", &[(&jval).into()]);
    }
}

fn call_two_strings(env: &mut JNIEnv, obj: &JObject, method: &str, a: &str, b: &str) {
    if let (Ok(ja), Ok(jb)) = (env.new_string(a), env.new_string(b)) {
        let _ = env.call_method(
            obj,
            method,
            "(Ljava/lang/String;Ljava/lang/String;)V",
            &[(&ja).into(), (&jb).into()],
        );
    }
}

fn notify_status(jvm: &Arc<jni::JavaVM>, target: &GlobalRef, status: &str) {
    if let Ok(mut env) = jvm.attach_current_thread() {
        call_string(&mut env, target.as_obj(), "onRecorderStatus", status);
    }
}

fn notify_level(jvm: &Arc<jni::JavaVM>, target: &GlobalRef, level: f32) {
    if let Ok(mut env) = jvm.attach_current_thread() {
        let _ = env.call_method(target.as_obj(), "onRecorderLevel", "(F)V", &[level.into()]);
    }
}

fn notify_elapsed(jvm: &Arc<jni::JavaVM>, target: &GlobalRef, elapsed_ms: u64) {
    if let Ok(mut env) = jvm.attach_current_thread() {
        let _ = env.call_method(
            target.as_obj(),
            "onRecorderElapsed",
            "(J)V",
            &[(elapsed_ms as jlong).into()],
        );
    }
}

fn notify_draft(jvm: &Arc<jni::JavaVM>, target: &GlobalRef, committed: &str, partial: &str) {
    if let Ok(mut env) = jvm.attach_current_thread() {
        call_two_strings(&mut env, target.as_obj(), "onRecorderDraft", committed, partial);
    }
}

fn notify_finalized(jvm: &Arc<jni::JavaVM>, target: &GlobalRef, note_id: &str, granularity: &str) {
    if let Ok(mut env) = jvm.attach_current_thread() {
        call_two_strings(&mut env, target.as_obj(), "onRecorderFinalized", note_id, granularity);
    }
}

fn notify_error(jvm: &Arc<jni::JavaVM>, target: &GlobalRef, note_id: &str, error: &str) {
    if let Ok(mut env) = jvm.attach_current_thread() {
        call_two_strings(&mut env, target.as_obj(), "onRecorderError", note_id, error);
    }
}

fn write_file_atomic(path: &Path, contents: &str) -> Result<(), String> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp_path = path.with_file_name(format!("{}.{}.tmp", file_name, seq));
    let write_res = (|| -> Result<(), String> {
        let mut f = File::create(&tmp_path).map_err(|e| e.to_string())?;
        f.write_all(contents.as_bytes()).map_err(|e| e.to_string())?;
        f.flush().map_err(|e| e.to_string())?;
        let _ = f.sync_all();
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e.to_string());
    }
    Ok(())
}

fn patch_wav_header(wav_path: &Path, total_samples: u64) -> Result<(), String> {
    let data_bytes = total_samples.saturating_mul(2).min(u32::MAX as u64) as u32;
    let header = recorder_core::wav_header(SAMPLE_RATE, CHANNELS, BITS_PER_SAMPLE, data_bytes);
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(wav_path)
        .map_err(|e| e.to_string())?;
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    file.write_all(&header).map_err(|e| e.to_string())?;
    file.flush().map_err(|e| e.to_string())?;
    Ok(())
}

fn open_input_stream(
    pcm_queue: Arc<Mutex<Vec<f32>>>,
    jvm: Arc<jni::JavaVM>,
    target: GlobalRef,
) -> Result<SendStream, String> {
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| "no microphone available".to_string())?;
    let config = cpal::StreamConfig {
        channels: CHANNELS,
        sample_rate: cpal::SampleRate(SAMPLE_RATE),
        buffer_size: cpal::BufferSize::Default,
    };
    let last_level = Arc::new(Mutex::new(Instant::now()));

    let stream = device
        .build_input_stream(
            &config,
            move |data: &[f32], _: &_| {
                if let Ok(mut q) = pcm_queue.lock() {
                    q.extend_from_slice(data);
                }
                let mut sum = 0.0f32;
                for &x in data {
                    sum += x * x;
                }
                let rms = (sum / data.len().max(1) as f32).sqrt();
                let level = (rms * 6.0).clamp(0.0, 1.0);
                if let Ok(mut last) = last_level.lock() {
                    if last.elapsed() >= Duration::from_millis(50) {
                        *last = Instant::now();
                        notify_level(&jvm, &target, level);
                    }
                }
            },
            |e| log::error!("recorder stream err: {}", e),
            None,
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(SendStream(stream))
}

fn spawn_draft_thread(
    draft_rx: crossbeam_channel::Receiver<Vec<f32>>,
    draft_cancel: Arc<AtomicBool>,
    jvm: Arc<jni::JavaVM>,
    target: GlobalRef,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut segment: Vec<f32> = Vec::new();
        let mut preroll: Vec<f32> = Vec::new();
        let mut has_speech = false;
        let mut silence_run = 0usize;
        let mut samples_since_tick = 0usize;
        let mut committed = String::new();
        let mut last_partial = String::new();

        while !draft_cancel.load(Ordering::SeqCst) {
            let chunk = match draft_rx.recv_timeout(Duration::from_millis(120)) {
                Ok(c) => c,
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            };
            if chunk.is_empty() {
                continue;
            }
            let rms = {
                let sum: f32 = chunk.iter().map(|x| x * x).sum();
                (sum / chunk.len() as f32).sqrt()
            };

            if !has_speech {
                preroll.extend_from_slice(&chunk);
                if preroll.len() > DRAFT_PREROLL_SAMPLES {
                    let drop_n = preroll.len() - DRAFT_PREROLL_SAMPLES;
                    preroll.drain(0..drop_n);
                }
                if rms >= DRAFT_SPEECH_RMS {
                    has_speech = true;
                    segment.clear();
                    segment.extend_from_slice(&preroll);
                    preroll.clear();
                    silence_run = 0;
                    samples_since_tick = chunk.len();
                }
                continue;
            }

            segment.extend_from_slice(&chunk);
            samples_since_tick += chunk.len();
            if rms < DRAFT_SPEECH_RMS {
                silence_run += chunk.len();
            } else {
                silence_run = 0;
            }

            let should_finalize_silence = silence_run >= DRAFT_FINALIZE_SILENCE_SAMPLES;
            let hit_cap = segment.len() >= DRAFT_MAX_SEGMENT_SAMPLES;

            if should_finalize_silence || hit_cap {
                let mut piece = if hit_cap {
                    let split = audio::find_quietest_split(
                        &segment,
                        DRAFT_MAX_SEGMENT_SAMPLES / 2,
                        segment.len(),
                    );
                    let tail = segment.split_off(split);
                    let head = std::mem::replace(&mut segment, tail);
                    silence_run = 0;
                    samples_since_tick = 0;
                    head
                } else {
                    has_speech = false;
                    silence_run = 0;
                    samples_since_tick = 0;
                    std::mem::take(&mut segment)
                };

                if piece.len() >= DRAFT_MIN_SEGMENT_SAMPLES && !draft_cancel.load(Ordering::SeqCst) {
                    if let Some(eng) = engine::get_engine() {
                        if let Ok(text) = engine::transcribe_background(&eng, std::mem::take(&mut piece)) {
                            let t = text.trim();
                            if !t.is_empty() {
                                if !committed.is_empty() {
                                    committed.push(' ');
                                }
                                committed.push_str(t);
                            }
                            last_partial.clear();
                            if !draft_cancel.load(Ordering::SeqCst) {
                                notify_draft(&jvm, &target, &committed, "");
                            }
                        }
                    }
                }
                continue;
            }

            if samples_since_tick >= DRAFT_TICK_SAMPLES && segment.len() >= DRAFT_MIN_SEGMENT_SAMPLES {
                samples_since_tick = 0;
                if draft_cancel.load(Ordering::SeqCst) {
                    break;
                }
                if let Some(eng) = engine::get_engine() {
                    let snapshot = segment.clone();
                    if let Ok(text) = engine::transcribe_background(&eng, snapshot) {
                        let t = text.trim();
                        if t != last_partial {
                            last_partial = t.to_string();
                            if !draft_cancel.load(Ordering::SeqCst) {
                                notify_draft(&jvm, &target, &committed, &last_partial);
                            }
                        }
                    }
                }
            }
        }
    })
}

fn spawn_writer_thread(
    wav_path: PathBuf,
    pcm_queue: Arc<Mutex<Vec<f32>>>,
    total_samples: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    draft_tx: crossbeam_channel::Sender<Vec<f32>>,
    jvm: Arc<jni::JavaVM>,
    target: GlobalRef,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut last_elapsed_emit = Instant::now();
        let mut last_header_patch = Instant::now();

        loop {
            let stopping = stop_flag.load(Ordering::SeqCst);
            let is_paused = paused.load(Ordering::SeqCst);

            let drained = {
                let mut q = pcm_queue.lock().unwrap_or_else(|p| p.into_inner());
                if q.is_empty() {
                    Vec::new()
                } else {
                    std::mem::take(&mut *q)
                }
            };

            if !drained.is_empty() {
                let bytes = recorder_core::samples_to_i16_le(&drained);
                let append_res = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&wav_path)
                    .and_then(|f| {
                        let mut w = BufWriter::new(f);
                        w.write_all(&bytes)?;
                        w.flush()
                    });
                if let Err(e) = append_res {
                    log::error!("recorder wav write failed: {}", e);
                } else {
                    total_samples.fetch_add(drained.len() as u64, Ordering::SeqCst);
                }
                if !is_paused && !stopping {
                    let _ = draft_tx.try_send(drained);
                }
            }

            let cur_samples = total_samples.load(Ordering::SeqCst);
            if last_elapsed_emit.elapsed() >= Duration::from_millis(250) {
                last_elapsed_emit = Instant::now();
                let ms = recorder_core::samples_duration_ms(cur_samples, SAMPLE_RATE);
                notify_elapsed(&jvm, &target, ms);
            }

            if last_header_patch.elapsed() >= Duration::from_secs(2) || stopping || is_paused {
                last_header_patch = Instant::now();
                if let Err(e) = patch_wav_header(&wav_path, cur_samples) {
                    log::warn!("recorder header patch failed: {}", e);
                }
            }

            if stopping {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        let cur_samples = total_samples.load(Ordering::SeqCst);
        let _ = patch_wav_header(&wav_path, cur_samples);
        let ms = recorder_core::samples_duration_ms(cur_samples, SAMPLE_RATE);
        notify_elapsed(&jvm, &target, ms);
    })
}

fn read_json_string_field(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\":", key);
    let idx = json.find(&needle)?;
    let rest = json[idx + needle.len()..].trim_start();
    if !rest.starts_with('"') {
        return None;
    }
    let mut chars = rest[1..].chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'b' => out.push('\u{08}'),
                'f' => out.push('\u{0C}'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if let Ok(code) = u32::from_str_radix(&hex, 16) {
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                }
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

fn read_json_u64_field(json: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{}\":", key);
    let idx = json.find(&needle)?;
    let rest = json[idx + needle.len()..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u64>().ok()
}

fn load_existing_meta_identity(meta_path: &Path, fallback_id: &str) -> (String, u64) {
    if let Ok(raw) = fs::read_to_string(meta_path) {
        let title = read_json_string_field(&raw, "title").unwrap_or_else(|| fallback_id.to_string());
        let created = read_json_u64_field(&raw, "created_at_ms").unwrap_or(0);
        return (title, created);
    }
    (fallback_id.to_string(), 0)
}

fn save_meta(note_dir: &Path, meta: &NoteMeta) {
    let _ = write_file_atomic(&note_dir.join("meta.json"), &recorder_core::format_meta_json(meta));
}

fn finalize_note(
    jvm: Arc<jni::JavaVM>,
    target: GlobalRef,
    note_dir: PathBuf,
    note_id: String,
    title: String,
    created_at_ms: u64,
    duration_hint_ms: u64,
) {
    if !try_begin_finalizing(&note_id) {
        log::info!("note {} is already finalizing; skipping duplicate request", note_id);
        notify_status(&jvm, &target, "Transcribing...");
        return;
    }
    let _finalizing_guard = FinalizingGuard(note_id.clone());

    if !note_dir.is_dir() {
        return;
    }

    let wav_path = note_dir.join("audio.wav");
    let meta_in_progress = NoteMeta {
        id: note_id.clone(),
        title: title.clone(),
        created_at_ms,
        duration_ms: duration_hint_ms,
        status: "transcribing".to_string(),
        granularity: "none".to_string(),
        model: engine::current_model_label(),
        preview: String::new(),
        word_count: 0,
        segment_count: 0,
        error: None,
    };
    save_meta(&note_dir, &meta_in_progress);
    notify_status(&jvm, &target, "Transcribing...");

    if !engine::is_current() {
        if let Err(err) = engine::ensure_loaded_from_thread(&jvm, &target) {
            let is_no_model = err.to_ascii_lowercase().contains("no speech model installed");
            let status = if is_no_model { "untranscribed" } else { "error" };
            let short_err = if is_no_model {
                "no speech model installed".to_string()
            } else {
                err.clone()
            };
            let meta = NoteMeta {
                id: note_id.clone(),
                title,
                created_at_ms,
                duration_ms: duration_hint_ms,
                status: status.to_string(),
                granularity: "none".to_string(),
                model: String::new(),
                preview: String::new(),
                word_count: 0,
                segment_count: 0,
                error: Some(short_err.clone()),
            };
            save_meta(&note_dir, &meta);
            let cb_err = if is_no_model {
                engine::NO_MODEL_STATUS.to_string()
            } else {
                short_err
            };
            notify_error(&jvm, &target, &note_id, &cb_err);
            return;
        }
    }

    let Some(eng) = engine::get_engine() else {
        let meta = NoteMeta {
            id: note_id.clone(),
            title,
            created_at_ms,
            duration_ms: duration_hint_ms,
            status: "untranscribed".to_string(),
            granularity: "none".to_string(),
            model: String::new(),
            preview: String::new(),
            word_count: 0,
            segment_count: 0,
            error: Some("no speech model installed".to_string()),
        };
        save_meta(&note_dir, &meta);
        notify_error(&jvm, &target, &note_id, engine::NO_MODEL_STATUS);
        return;
    };

    let mut wav_bytes = Vec::new();
    if let Err(e) = File::open(&wav_path).and_then(|mut f| f.read_to_end(&mut wav_bytes)) {
        let msg = format!("cannot read audio.wav: {}", e);
        save_meta(
            &note_dir,
            &NoteMeta {
                id: note_id.clone(),
                title,
                created_at_ms,
                duration_ms: duration_hint_ms,
                status: "error".to_string(),
                granularity: "none".to_string(),
                model: engine::current_model_label(),
                preview: String::new(),
                word_count: 0,
                segment_count: 0,
                error: Some(msg.clone()),
            },
        );
        notify_error(&jvm, &target, &note_id, &msg);
        return;
    }

    let (sample_rate, samples) = match recorder_core::parse_wav_i16_mono_16k(&wav_bytes) {
        Ok(parsed) => parsed,
        Err(e) => {
            save_meta(
                &note_dir,
                &NoteMeta {
                    id: note_id.clone(),
                    title,
                    created_at_ms,
                    duration_ms: duration_hint_ms,
                    status: "error".to_string(),
                    granularity: "none".to_string(),
                    model: engine::current_model_label(),
                    preview: String::new(),
                    word_count: 0,
                    segment_count: 0,
                    error: Some(e.clone()),
                },
            );
            notify_error(&jvm, &target, &note_id, &e);
            return;
        }
    };

    let duration_ms = recorder_core::samples_duration_ms(samples.len() as u64, sample_rate);
    let model_label = engine::current_model_label();

    if samples.is_empty() || endpoint::speech_range(&samples).is_empty() {
        let data = TranscriptData {
            granularity: "none".to_string(),
            duration_ms,
            model: model_label.clone(),
            text: String::new(),
            words: Vec::new(),
            segments: Vec::new(),
        };
        let _ = write_file_atomic(
            &note_dir.join("transcript.json"),
            &recorder_core::format_transcript_json(&data),
        );
        save_meta(
            &note_dir,
            &NoteMeta {
                id: note_id.clone(),
                title,
                created_at_ms,
                duration_ms,
                status: "ready".to_string(),
                granularity: "none".to_string(),
                model: model_label,
                preview: String::new(),
                word_count: 0,
                segment_count: 0,
                error: None,
            },
        );
        notify_finalized(&jvm, &target, &note_id, "none");
        return;
    }

    // Chunked pass respecting engine::MAX_RUN_SAMPLES (60 s max per conformer run).
    let mut all_words: Vec<TimedItem> = Vec::new();
    let mut all_segments: Vec<TimedItem> = Vec::new();
    let mut full_text_parts: Vec<String> = Vec::new();
    let mut used_model_label = model_label.clone();

    let mut offset_samples = 0usize;
    while offset_samples < samples.len() {
        let rest = &samples[offset_samples..];
        let take = engine::next_run_len(rest);
        let chunk = &rest[..take];
        let chunk_offset_ms = recorder_core::samples_duration_ms(offset_samples as u64, sample_rate);
        let chunk_duration_ms = recorder_core::samples_duration_ms(take as u64, sample_rate);

        match engine::transcribe_timestamped_shared(&eng, chunk) {
            Ok((Some(t), _ts_kind, lbl)) => {
                if !lbl.is_empty() {
                    used_model_label = lbl;
                }
                let txt = t.text.trim();
                if !txt.is_empty() {
                    full_text_parts.push(txt.to_string());
                }

                // Priority A: engine words
                let raw_words: Vec<RawWord> = t
                    .words
                    .iter()
                    .map(|w| RawWord {
                        text: w.text.clone(),
                        start_ms: w.t0_ms,
                        end_ms: w.t1_ms,
                    })
                    .collect();
                let words = recorder_core::raw_words_to_items(&raw_words, chunk_offset_ms);
                if recorder_core::has_usable_timestamps(&words, chunk_duration_ms) {
                    all_words.extend(words);
                } else {
                    // Priority B: merge engine tokens
                    let raw_tokens: Vec<RawToken> = t
                        .tokens
                        .iter()
                        .map(|tok| RawToken {
                            text: tok.text.clone(),
                            start_ms: tok.t0_ms,
                            end_ms: tok.t1_ms,
                            word_index: tok.word_index,
                        })
                        .collect();
                    let merged = recorder_core::merge_tokens_into_words(&raw_tokens, chunk_offset_ms);
                    if recorder_core::has_usable_timestamps(&merged, chunk_duration_ms) {
                        all_words.extend(merged);
                    }
                }

                // Priority C: engine segments (kept alongside words or as fallback)
                let raw_segs: Vec<RawSegment> = t
                    .segments
                    .iter()
                    .map(|s| RawSegment {
                        text: s.text.clone(),
                        start_ms: s.t0_ms,
                        end_ms: s.t1_ms,
                    })
                    .collect();
                let segs = recorder_core::raw_segments_to_items(&raw_segs, chunk_offset_ms);
                if recorder_core::has_usable_timestamps(&segs, chunk_duration_ms) {
                    all_segments.extend(segs);
                }
            }
            Ok((None, _ts_kind, lbl)) => {
                if !lbl.is_empty() {
                    used_model_label = lbl;
                }
            }
            Err(e) => {
                save_meta(
                    &note_dir,
                    &NoteMeta {
                        id: note_id.clone(),
                        title,
                        created_at_ms,
                        duration_ms,
                        status: "error".to_string(),
                        granularity: "none".to_string(),
                        model: used_model_label,
                        preview: String::new(),
                        word_count: 0,
                        segment_count: 0,
                        error: Some(e.clone()),
                    },
                );
                notify_error(&jvm, &target, &note_id, &e);
                return;
            }
        }
        offset_samples += take;
    }

    let mut full_text = full_text_parts.join(" ");
    let mut words = recorder_core::normalize_items(all_words, duration_ms);
    let mut segments = recorder_core::normalize_items(all_segments, duration_ms);

    let granularity = if recorder_core::has_usable_timestamps(&words, duration_ms) {
        if segments.is_empty() {
            segments = recorder_core::group_words_into_segments(&words, 600, 12);
        }
        "word".to_string()
    } else if recorder_core::has_usable_timestamps(&segments, duration_ms) {
        words.clear();
        "segment".to_string()
    } else {
        // Priority D: adaptive energy-VAD segmentation fallback.
        let vad_ranges = recorder_core::detect_energy_segments(&samples, sample_rate, 30_000);
        let mut vad_segments: Vec<TimedItem> = Vec::new();
        let mut vad_texts: Vec<String> = Vec::new();
        for (s, e) in vad_ranges {
            let slice = samples[s..e].to_vec();
            if let Ok(text) = engine::transcribe_shared(&eng, slice) {
                let t = text.trim();
                if !t.is_empty() {
                    vad_segments.push(TimedItem {
                        text: t.to_string(),
                        start_ms: recorder_core::samples_duration_ms(s as u64, sample_rate),
                        end_ms: recorder_core::samples_duration_ms(e as u64, sample_rate),
                    });
                    vad_texts.push(t.to_string());
                }
            }
        }
        segments = recorder_core::normalize_items(vad_segments, duration_ms);
        if !segments.is_empty() {
            if full_text.is_empty() {
                full_text = vad_texts.join(" ");
            }
            "segment".to_string()
        } else if !full_text.trim().is_empty() {
            segments.push(TimedItem {
                text: full_text.trim().to_string(),
                start_ms: 0,
                end_ms: duration_ms,
            });
            "segment".to_string()
        } else {
            "none".to_string()
        }
    };

    if full_text.trim().is_empty() {
        full_text = segments
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
    }

    let word_count = if !words.is_empty() {
        words.len()
    } else {
        full_text.split_whitespace().count()
    };
    let segment_count = segments.len();
    let preview = recorder_core::make_preview(&full_text, 160);

    let transcript = TranscriptData {
        granularity: granularity.clone(),
        duration_ms,
        model: used_model_label.clone(),
        text: full_text,
        words,
        segments,
    };

    if !note_dir.is_dir() {
        return;
    }
    if let Err(e) = write_file_atomic(
        &note_dir.join("transcript.json"),
        &recorder_core::format_transcript_json(&transcript),
    ) {
        notify_error(&jvm, &target, &note_id, &e);
        return;
    }

    let meta = NoteMeta {
        id: note_id.clone(),
        title,
        created_at_ms,
        duration_ms,
        status: "ready".to_string(),
        granularity: granularity.clone(),
        model: used_model_label,
        preview,
        word_count,
        segment_count,
        error: None,
    };
    save_meta(&note_dir, &meta);
    notify_status(&jvm, &target, "Ready");
    notify_finalized(&jvm, &target, &note_id, &granularity);
}

fn ensure_global_refs(
    env: &mut JNIEnv,
    target: &JObject,
    recordings_root: Option<PathBuf>,
) -> Option<(Arc<jni::JavaVM>, GlobalRef, PathBuf)> {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    if g.jvm.is_none() {
        if let Ok(vm) = env.get_java_vm() {
            g.jvm = Some(Arc::new(vm));
        }
    }
    if g.target_ref.is_none() {
        if let Ok(r) = env.new_global_ref(target) {
            g.target_ref = Some(r);
        }
    }
    if let Some(root) = recordings_root {
        let _ = fs::create_dir_all(&root);
        g.root_dir = Some(root);
    }
    Some((g.jvm.clone()?, g.target_ref.clone()?, g.root_dir.clone()?))
}

#[no_mangle]
pub extern "system" fn Java_dev_notune_transcribe_RecorderNative_initNative(
    mut env: JNIEnv,
    _class: JClass,
    target: JObject,
    recordings_root_dir: JString,
) {
    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info),
    );
    let root = jstring_to_string(&mut env, &recordings_root_dir);
    let refs = ensure_global_refs(&mut env, &target, if root.is_empty() { None } else { Some(PathBuf::from(root)) });
    if let Some((jvm, target_ref, _)) = refs {
        if !engine::is_current() {
            std::thread::spawn(move || {
                let _ = engine::ensure_loaded_from_thread(&jvm, &target_ref);
            });
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_notune_transcribe_RecorderNative_startRecording(
    mut env: JNIEnv,
    _class: JClass,
    target: JObject,
    note_id_j: JString,
    title_j: JString,
    created_at_ms: jlong,
) -> jboolean {
    let note_id = jstring_to_string(&mut env, &note_id_j);
    let title = jstring_to_string(&mut env, &title_j);
    if !recorder_core::is_valid_note_id(&note_id) {
        log::error!("invalid note_id rejected: {}", note_id);
        return JNI_FALSE;
    }

    let (jvm, target_ref, root_dir) = match ensure_global_refs(&mut env, &target, None) {
        Some(v) => v,
        None => return JNI_FALSE,
    };

    {
        let g = STATE.lock().unwrap_or_else(|p| p.into_inner());
        if g.active.is_some() {
            return JNI_FALSE;
        }
    }

    let note_dir = root_dir.join(&note_id);
    if let Err(e) = fs::create_dir_all(&note_dir) {
        notify_error(&jvm, &target_ref, &note_id, &e.to_string());
        return JNI_FALSE;
    }

    let wav_path = note_dir.join("audio.wav");
    let header = recorder_core::wav_header(SAMPLE_RATE, CHANNELS, BITS_PER_SAMPLE, 0);
    if let Err(e) = File::create(&wav_path).and_then(|mut f| f.write_all(&header)) {
        notify_error(&jvm, &target_ref, &note_id, &e.to_string());
        return JNI_FALSE;
    }

    let created = if created_at_ms < 0 { 0 } else { created_at_ms as u64 };
    save_meta(
        &note_dir,
        &NoteMeta {
            id: note_id.clone(),
            title: title.clone(),
            created_at_ms: created,
            duration_ms: 0,
            status: "recording".to_string(),
            granularity: "none".to_string(),
            model: engine::current_model_label(),
            preview: String::new(),
            word_count: 0,
            segment_count: 0,
            error: None,
        },
    );

    let pcm_queue = Arc::new(Mutex::new(Vec::<f32>::new()));
    let total_samples = Arc::new(AtomicU64::new(0));
    let paused = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let draft_cancel = Arc::new(AtomicBool::new(false));

    let stream = match open_input_stream(pcm_queue.clone(), jvm.clone(), target_ref.clone()) {
        Ok(s) => s,
        Err(e) => {
            let _ = fs::remove_dir_all(&note_dir);
            notify_error(&jvm, &target_ref, &note_id, &e);
            return JNI_FALSE;
        }
    };

    let (draft_tx, draft_rx) = crossbeam_channel::bounded::<Vec<f32>>(16);
    let draft_handle = spawn_draft_thread(draft_rx, draft_cancel.clone(), jvm.clone(), target_ref.clone());
    let writer_handle = spawn_writer_thread(
        wav_path.clone(),
        pcm_queue.clone(),
        total_samples.clone(),
        paused.clone(),
        stop_flag.clone(),
        draft_tx,
        jvm.clone(),
        target_ref.clone(),
    );

    {
        let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
        g.active = Some(ActiveSession {
            note_id,
            title,
            created_at_ms: created,
            note_dir,
            wav_path,
            paused,
            stop_flag,
            cancel_flag,
            draft_cancel,
            pcm_queue,
            total_samples,
            stream: Some(stream),
            writer_handle: Some(writer_handle),
            draft_handle: Some(draft_handle),
        });
    }

    notify_status(&jvm, &target_ref, "Recording");
    JNI_TRUE
}

#[no_mangle]
pub extern "system" fn Java_dev_notune_transcribe_RecorderNative_pauseRecording(
    _env: JNIEnv,
    _class: JClass,
) {
    let info = {
        let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
        let Some(active) = g.active.as_mut() else {
            return;
        };
        active.paused.store(true, Ordering::SeqCst);
        active.stream = None; // Drop cpal::Stream immediately so mic indicator turns off.
        let samples = active.total_samples.load(Ordering::SeqCst);
        let duration_ms = recorder_core::samples_duration_ms(samples, SAMPLE_RATE);
        save_meta(
            &active.note_dir,
            &NoteMeta {
                id: active.note_id.clone(),
                title: active.title.clone(),
                created_at_ms: active.created_at_ms,
                duration_ms,
                status: "paused".to_string(),
                granularity: "none".to_string(),
                model: engine::current_model_label(),
                preview: String::new(),
                word_count: 0,
                segment_count: 0,
                error: None,
            },
        );
        let _ = patch_wav_header(&active.wav_path, samples);
        (g.jvm.clone(), g.target_ref.clone())
    };
    if let (Some(jvm), Some(target)) = info {
        notify_status(&jvm, &target, "Paused");
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_notune_transcribe_RecorderNative_resumeRecording(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    let (jvm, target, pcm_queue, note_id, title, created_at_ms, note_dir, samples) = {
        let g = STATE.lock().unwrap_or_else(|p| p.into_inner());
        let Some(active) = g.active.as_ref() else {
            return JNI_FALSE;
        };
        let (Some(jvm), Some(target)) = (g.jvm.clone(), g.target_ref.clone()) else {
            return JNI_FALSE;
        };
        (
            jvm,
            target,
            active.pcm_queue.clone(),
            active.note_id.clone(),
            active.title.clone(),
            active.created_at_ms,
            active.note_dir.clone(),
            active.total_samples.load(Ordering::SeqCst),
        )
    };

    let stream = match open_input_stream(pcm_queue, jvm.clone(), target.clone()) {
        Ok(s) => s,
        Err(e) => {
            notify_error(&jvm, &target, &note_id, &e);
            return JNI_FALSE;
        }
    };

    {
        let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(active) = g.active.as_mut() {
            if active.note_id == note_id {
                active.paused.store(false, Ordering::SeqCst);
                active.stream = Some(stream);
            }
        }
    }

    let duration_ms = recorder_core::samples_duration_ms(samples, SAMPLE_RATE);
    save_meta(
        &note_dir,
        &NoteMeta {
            id: note_id,
            title,
            created_at_ms,
            duration_ms,
            status: "recording".to_string(),
            granularity: "none".to_string(),
            model: engine::current_model_label(),
            preview: String::new(),
            word_count: 0,
            segment_count: 0,
            error: None,
        },
    );
    notify_status(&jvm, &target, "Recording");
    JNI_TRUE
}

fn finish_active_session(transcribe_now: bool, cancel: bool) {
    let (session, jvm, target) = {
        let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
        let Some(s) = g.active.take() else {
            return;
        };
        (s, g.jvm.clone(), g.target_ref.clone())
    };

    let mut session = session;
    session.cancel_flag.store(cancel, Ordering::SeqCst);
    session.draft_cancel.store(true, Ordering::SeqCst);
    session.stop_flag.store(true, Ordering::SeqCst);
    session.stream = None; // Drop audio stream first.

    if let Some(h) = session.writer_handle.take() {
        let _ = h.join();
    }
    // Detach draft_handle rather than blocking the calling (UI) thread on an
    // in-flight CPU transcription; draft_cancel stops it once the current run
    // finishes, and GLOBAL_ENGINE serializes inference with finalize_note.
    drop(session.draft_handle.take());

    let total_samples = session.total_samples.load(Ordering::SeqCst);
    let duration_ms = recorder_core::samples_duration_ms(total_samples, SAMPLE_RATE);

    if cancel {
        let _ = fs::remove_dir_all(&session.note_dir);
        if let (Some(jvm), Some(target)) = (jvm, target) {
            notify_status(&jvm, &target, "Idle");
        }
        return;
    }

    let _ = patch_wav_header(&session.wav_path, total_samples);

    if transcribe_now {
        if let (Some(j), Some(t)) = (&jvm, &target) {
            let jvm = j.clone();
            let target = t.clone();
            let note_dir = session.note_dir;
            let note_id = session.note_id;
            let title = session.title;
            let created_at_ms = session.created_at_ms;
            std::thread::spawn(move || {
                finalize_note(jvm, target, note_dir, note_id, title, created_at_ms, duration_ms);
            });
            return;
        }
    }

    save_meta(
        &session.note_dir,
        &NoteMeta {
            id: session.note_id,
            title: session.title,
            created_at_ms: session.created_at_ms,
            duration_ms,
            status: "untranscribed".to_string(),
            granularity: "none".to_string(),
            model: String::new(),
            preview: String::new(),
            word_count: 0,
            segment_count: 0,
            error: None,
        },
    );
    if let (Some(jvm), Some(target)) = (jvm, target) {
        notify_status(&jvm, &target, "Idle");
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_notune_transcribe_RecorderNative_stopRecording(
    _env: JNIEnv,
    _class: JClass,
    transcribe_now: jboolean,
) {
    finish_active_session(transcribe_now == JNI_TRUE, false);
}

#[no_mangle]
pub extern "system" fn Java_dev_notune_transcribe_RecorderNative_cancelRecording(
    _env: JNIEnv,
    _class: JClass,
) {
    finish_active_session(false, true);
}

#[no_mangle]
pub extern "system" fn Java_dev_notune_transcribe_RecorderNative_retranscribeNote(
    mut env: JNIEnv,
    _class: JClass,
    target: JObject,
    recordings_root_dir: JString,
    note_id_j: JString,
) {
    let root = jstring_to_string(&mut env, &recordings_root_dir);
    let note_id = jstring_to_string(&mut env, &note_id_j);
    if !recorder_core::is_valid_note_id(&note_id) || root.is_empty() {
        return;
    }
    let Some((jvm, target_ref, root_dir)) =
        ensure_global_refs(&mut env, &target, Some(PathBuf::from(root)))
    else {
        return;
    };
    let note_dir = root_dir.join(&note_id);
    if !note_dir.join("audio.wav").is_file() {
        notify_error(&jvm, &target_ref, &note_id, "audio file not found");
        return;
    }
    let (title, created_at_ms) = load_existing_meta_identity(&note_dir.join("meta.json"), &note_id);
    std::thread::spawn(move || {
        finalize_note(jvm, target_ref, note_dir, note_id, title, created_at_ms, 0);
    });
}

#[no_mangle]
pub extern "system" fn Java_dev_notune_transcribe_RecorderNative_isRecordingActive(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    let g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    if g.active.is_some() {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_notune_transcribe_RecorderNative_activeNoteId(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    let id = {
        let g = STATE.lock().unwrap_or_else(|p| p.into_inner());
        g.active
            .as_ref()
            .map(|a| a.note_id.clone())
            .unwrap_or_default()
    };
    env.new_string(id)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}
