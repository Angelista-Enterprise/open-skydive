//! Voice input with early start.
//!
//! The microphone is recorded continuously while listening. A segmenter cuts
//! the audio at natural pauses and each phrase is transcribed and sent to the
//! agent right away, so Open Skydive starts on the first part of a request while
//! you are still describing the rest, and later phrases arrive as live
//! direction mid-task.

use crate::agent::AgentCmd;
use crate::config::{SpeechEngine, VoiceConfig};
use crate::shared::{Shared, Status};
use anyhow::{anyhow, bail, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{Receiver, Sender};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

const TARGET_RATE: u32 = 16_000;
const TICK: Duration = Duration::from_millis(50);
const MAX_PHRASE_SECS: f32 = 12.0;
/// Utterances up to this long, followed by this much silence, are cut early
/// while a task or reply is running (spoken commands).
const QUICK_PHRASE_SECS: f32 = 1.1;
const QUICK_PAUSE_SECS: f32 = 0.4;

struct Buf {
    samples: Mutex<Vec<f32>>,
    rate: AtomicU32,
    recording: AtomicBool,
}

pub struct Voice {
    shared: Arc<Shared>,
    agent: Sender<AgentCmd>,
    stream: Option<cpal::Stream>,
    buf: Arc<Buf>,
}

impl Voice {
    pub fn new(shared: Arc<Shared>, agent: Sender<AgentCmd>) -> Self {
        Self {
            shared,
            agent,
            stream: None,
            buf: Arc::new(Buf {
                samples: Mutex::new(Vec::new()),
                rate: AtomicU32::new(TARGET_RATE),
                recording: AtomicBool::new(false),
            }),
        }
    }

    pub fn is_listening(&self) -> bool {
        self.stream.is_some()
    }

    pub fn toggle(&mut self) {
        if self.is_listening() {
            self.stop();
        } else if let Err(e) = self.start() {
            self.shared
                .push_feed(crate::shared::FeedKind::Error, format!("Microphone: {e:#}"));
        }
    }

    pub fn start(&mut self) -> Result<()> {
        if self.stream.is_some() {
            return Ok(());
        }
        let cfg = self.shared.config.read().voice.clone();
        if !cfg.enabled {
            bail!("voice input is turned off in the config");
        }
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| anyhow!("no microphone found"))?;
        let supported = device.default_input_config()?;
        let channels = supported.channels() as usize;
        self.buf.rate.store(supported.sample_rate(), Ordering::SeqCst);
        self.buf.samples.lock().clear();
        let config = supported.config();
        let buf = self.buf.clone();

        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => device.build_input_stream(
                config,
                move |data: &[f32], _| push_frames(&buf, data.iter().copied(), channels),
                |e| log::warn!("microphone: {e}"),
                None,
            )?,
            cpal::SampleFormat::I16 => device.build_input_stream(
                config,
                move |data: &[i16], _| {
                    push_frames(&buf, data.iter().map(|s| *s as f32 / 32768.0), channels)
                },
                |e| log::warn!("microphone: {e}"),
                None,
            )?,
            cpal::SampleFormat::U16 => device.build_input_stream(
                config,
                move |data: &[u16], _| {
                    push_frames(
                        &buf,
                        data.iter().map(|s| (*s as f32 - 32768.0) / 32768.0),
                        channels,
                    )
                },
                |e| log::warn!("microphone: {e}"),
                None,
            )?,
            other => bail!("unsupported microphone sample format {other:?}"),
        };
        stream.play()?;
        self.stream = Some(stream);
        self.buf.recording.store(true, Ordering::SeqCst);

        // Segmenter → transcriber pipeline. Phrases are transcribed in order
        // on one thread so they reach the agent in the order spoken.
        let (seg_tx, seg_rx) = crossbeam_channel::unbounded::<(Vec<f32>, u32)>();
        let shared = self.shared.clone();
        let agent = self.agent.clone();
        let vcfg = cfg.clone();
        std::thread::Builder::new()
            .name("transcriber".into())
            .spawn(move || transcriber(shared, agent, vcfg, seg_rx))?;
        let shared = self.shared.clone();
        let buf = self.buf.clone();
        std::thread::Builder::new()
            .name("segmenter".into())
            .spawn(move || segmenter(shared, buf, cfg, seg_tx))?;

        if !self.shared.running.load(Ordering::SeqCst) {
            self.shared.set_status(Status::Listening);
        }
        self.shared.ui.lock().live_transcript.clear();
        Ok(())
    }

    pub fn stop(&mut self) {
        self.buf.recording.store(false, Ordering::SeqCst);
        if let Some(s) = self.stream.take() {
            let _ = s.pause();
            drop(s);
        }
        if self.shared.status() == Status::Listening {
            self.shared.set_status(Status::Idle);
        }
        self.shared.ui.lock().mic_levels.clear();
    }
}

fn push_frames(buf: &Buf, data: impl Iterator<Item = f32>, channels: usize) {
    let mut s = buf.samples.lock();
    let mut acc = 0.0;
    for (i, v) in data.enumerate() {
        acc += v;
        if (i + 1) % channels.max(1) == 0 {
            s.push(acc / channels.max(1) as f32);
            acc = 0.0;
        }
    }
}

fn rms(s: &[f32]) -> f32 {
    if s.is_empty() {
        return 0.0;
    }
    (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt()
}

fn segmenter(shared: Arc<Shared>, buf: Arc<Buf>, cfg: VoiceConfig, out: Sender<(Vec<f32>, u32)>) {
    let rate = buf.rate.load(Ordering::SeqCst).max(8000) as usize;
    let tick = rate * TICK.as_millis() as usize / 1000;
    let pause = (cfg.pause_seconds.max(0.2) * rate as f32) as usize;
    // While working, a short word followed by a short pause ("stop", "wait")
    // is cut right away so spoken commands act almost instantly.
    let quick_pause = (QUICK_PAUSE_SECS * rate as f32) as usize;
    let quick_len = (QUICK_PHRASE_SECS * rate as f32) as usize;
    let max_len = (MAX_PHRASE_SECS * rate as f32) as usize;
    // Our own copy of the audio. The microphone callback only appends to
    // `buf.samples`; we take what it wrote each tick, so it never waits on us.
    let mut audio: Vec<f32> = Vec::new();
    let mut seg_start = 0usize;
    let mut scanned = 0usize;
    let mut first_voice: Option<usize> = None;
    let mut last_voice: Option<usize> = None;

    loop {
        std::thread::sleep(TICK);
        let recording = buf.recording.load(Ordering::SeqCst);
        {
            let mut s = buf.samples.lock();
            audio.append(&mut s);
        }
        let len = audio.len();

        // Level meter for the waveform in the bar.
        let mut levels = Vec::new();
        while scanned + tick <= len {
            let level = rms(&audio[scanned..scanned + tick]);
            if level > cfg.silence_threshold {
                if first_voice.is_none_or(|f| f < seg_start) {
                    first_voice = Some(scanned);
                }
                last_voice = Some(scanned + tick);
            }
            levels.push(level);
            scanned += tick;
        }
        if !levels.is_empty() {
            let mut ui = shared.ui.lock();
            ui.mic_levels.extend(levels);
            while ui.mic_levels.len() > 64 {
                ui.mic_levels.pop_front();
            }
            drop(ui);
            shared.repaint();
        }

        let voiced = last_voice.is_some_and(|v| v > seg_start);
        let silence = last_voice.map(|v| len.saturating_sub(v)).unwrap_or(0);
        let paused = voiced && silence >= pause;
        let too_long = len - seg_start >= max_len;
        let working = shared.running.load(Ordering::SeqCst) || shared.chatting.load(Ordering::SeqCst)
            || crate::speech::is_speaking();
        let spoken = match (first_voice, last_voice) {
            (Some(f), Some(l)) if f >= seg_start && l > f => l - f,
            _ => usize::MAX,
        };
        let quick = working && voiced && spoken <= quick_len && silence >= quick_pause;
        let cut = if !recording {
            true
        } else if cfg.early_start {
            voiced && (paused || too_long || quick)
        } else {
            false
        };
        if cut {
            if voiced {
                let _ = out.send((audio[seg_start..len].to_vec(), rate as u32));
            }
            seg_start = len;
            first_voice = None;
        }
        if !recording {
            buf.samples.lock().clear();
            return;
        }
        // Drop old silence and sent audio so memory stays bounded.
        if !voiced && len - seg_start > rate * 2 {
            seg_start = len - rate / 2;
        }
        if seg_start > rate * 4 {
            audio.drain(..seg_start);
            scanned -= seg_start;
            last_voice = last_voice.map(|v| v.saturating_sub(seg_start));
            first_voice = first_voice.and_then(|v| v.checked_sub(seg_start));
            seg_start = 0;
        }
    }
}

const HALLUCINATIONS: &[&str] = &[
    "you",
    "thank you.",
    "thank you",
    "thanks for watching!",
    "thanks for watching.",
    "bye.",
    ".",
];

fn transcriber(
    shared: Arc<Shared>,
    agent: Sender<AgentCmd>,
    cfg: VoiceConfig,
    rx: Receiver<(Vec<f32>, u32)>,
) {
    let http = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .tcp_nodelay(true)
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            log::error!("http client: {e}");
            return;
        }
    };
    if cfg.engine == SpeechEngine::System
        && let Err(e) = system::authorize()
    {
        shared.push_feed(crate::shared::FeedKind::Error, format!("Microphone: {e:#}"));
        return;
    }
    for (seg, rate) in rx.iter() {
        let result = match cfg.engine {
            SpeechEngine::System => system::transcribe(&seg, rate, cfg.language.as_deref()),
            SpeechEngine::Api => transcribe(&http, &cfg, &seg, rate),
        };
        match result {
            Ok(text) => {
                let t = text.trim().to_string();
                if t.is_empty() || HALLUCINATIONS.contains(&t.to_lowercase().as_str()) {
                    continue;
                }
                // The microphone hearing the agent's own voice.
                if crate::speech::is_echo(&t) {
                    log::debug!("ignored echo: {t}");
                    continue;
                }
                // The user talked over the agent: stop speaking. A bare
                // "stop"/"wait" only meant "be quiet": don't send it on.
                let was_speaking = crate::speech::is_speaking();
                crate::speech::stop();
                let idle = !shared.running.load(Ordering::SeqCst) && !shared.chatting.load(Ordering::SeqCst);
                if was_speaking
                    && idle
                    && matches!(
                        crate::intent::classify(&t, false, false),
                        Some(crate::intent::Intent::Stop | crate::intent::Intent::Pause)
                    )
                {
                    continue;
                }
                {
                    let mut ui = shared.ui.lock();
                    if !ui.live_transcript.is_empty() {
                        ui.live_transcript.push(' ');
                    }
                    ui.live_transcript.push_str(&t);
                }
                // "stop", "wait", "go ahead"… act at once, without the model.
                if crate::intent::handle(&shared, &agent, &t) {
                    continue;
                }
                let to_chat = shared.voice_to_chat.load(Ordering::SeqCst)
                    && !shared.running.load(Ordering::SeqCst);
                let _ = agent.send(if to_chat { AgentCmd::Chat(t) } else { AgentCmd::Message(t) });
            }
            Err(e) => shared.push_feed(crate::shared::FeedKind::Error, format!("Transcription: {e:#}")),
        }
    }
}

/// Linear resample to 16 kHz mono 16-bit WAV and send to an
/// OpenAI-compatible transcription endpoint.
fn transcribe(
    http: &reqwest::blocking::Client,
    cfg: &VoiceConfig,
    samples: &[f32],
    rate: u32,
) -> Result<String> {
    let wav = encode_wav(samples, rate)?;
    let mut form = reqwest::blocking::multipart::Form::new()
        .part(
            "file",
            reqwest::blocking::multipart::Part::bytes(wav)
                .file_name("speech.wav")
                .mime_str("audio/wav")?,
        )
        .text("model", cfg.model.clone())
        .text("response_format", "json");
    if let Some(lang) = &cfg.language {
        form = form.text("language", lang.clone());
    }
    let mut rb = http
        .post(crate::llm::endpoint(&cfg.base_url, "audio/transcriptions"))
        .multipart(form);
    if let Some(k) = cfg.api_key() {
        rb = rb.bearer_auth(k);
    }
    let resp = rb.send()?;
    if !resp.status().is_success() {
        return Err(crate::llm::http_error(resp));
    }
    let v: serde_json::Value = resp.json()?;
    Ok(v["text"].as_str().unwrap_or_default().to_string())
}

/// On-device recognition with the macOS Speech framework.
#[cfg(target_os = "macos")]
mod system {
    use anyhow::{anyhow, bail, Result};
    use block2::RcBlock;
    use objc2::AllocAnyThread;
    use objc2_avf_audio::{AVAudioFormat, AVAudioPCMBuffer};
    use objc2_foundation::{NSBundle, NSError, NSLocale, NSOperationQueue, NSString};
    use objc2_speech::{
        SFSpeechAudioBufferRecognitionRequest, SFSpeechRecognitionResult, SFSpeechRecognizer,
        SFSpeechRecognizerAuthorizationStatus as Auth,
    };
    use std::time::Duration;

    const TURN_ON: &str = "Speech Recognition is off for Open Skydive. Turn it on in System \
        Settings → Privacy & Security → Speech Recognition.";

    /// Asking for permission without a usage description in Info.plist
    /// makes macOS kill the process, so check first (an unbundled binary
    /// run from a terminal has none).
    fn has_usage_description() -> bool {
        let key = NSString::from_str("NSSpeechRecognitionUsageDescription");
        NSBundle::mainBundle().objectForInfoDictionaryKey(&key).is_some()
    }

    /// Make sure the user allowed speech recognition, asking once if needed.
    pub fn authorize() -> Result<()> {
        // SAFETY: class methods without preconditions; the handler block
        // only sends on a channel and may run on any thread.
        unsafe {
            match SFSpeechRecognizer::authorizationStatus() {
                Auth::Authorized => return Ok(()),
                Auth::NotDetermined => {}
                _ => bail!(TURN_ON),
            }
            if !has_usage_description() {
                bail!(
                    "on-device speech needs the app bundle (run scripts/bundle-macos.sh), \
                     or set [voice] engine = \"api\""
                );
            }
            let (tx, rx) = crossbeam_channel::bounded::<Auth>(1);
            let handler = RcBlock::new(move |status: Auth| {
                let _ = tx.try_send(status);
            });
            SFSpeechRecognizer::requestAuthorization(&handler);
            match rx.recv_timeout(Duration::from_secs(120)) {
                Ok(Auth::Authorized) => Ok(()),
                _ => bail!(TURN_ON),
            }
        }
    }

    /// Transcribe one phrase of mono samples. An empty string means no speech.
    pub fn transcribe(samples: &[f32], rate: u32, language: Option<&str>) -> Result<String> {
        if samples.is_empty() {
            return Ok(String::new());
        }
        // SAFETY: plain Speech/AVFAudio calls on objects we own. The buffer
        // is allocated for `samples.len()` mono float frames before the copy.
        unsafe {
            let recognizer = match language {
                Some(lang) => {
                    let locale = NSLocale::initWithLocaleIdentifier(
                        NSLocale::alloc(),
                        &NSString::from_str(&lang.replace('-', "_")),
                    );
                    SFSpeechRecognizer::initWithLocale(SFSpeechRecognizer::alloc(), &locale)
                        .ok_or_else(|| anyhow!("no speech recognizer for language {lang}"))?
                }
                None => SFSpeechRecognizer::new(),
            };
            if !recognizer.isAvailable() {
                bail!("speech recognition is not available right now");
            }
            // Deliver results on a background queue, not the main thread.
            recognizer.setQueue(&NSOperationQueue::new());

            let request = SFSpeechAudioBufferRecognitionRequest::new();
            request.setShouldReportPartialResults(false);
            request.setAddsPunctuation(true);
            if recognizer.supportsOnDeviceRecognition() {
                request.setRequiresOnDeviceRecognition(true);
            }

            let format = AVAudioFormat::initStandardFormatWithSampleRate_channels(
                AVAudioFormat::alloc(),
                rate as f64,
                1,
            )
            .ok_or_else(|| anyhow!("audio format"))?;
            let frames = samples.len() as u32;
            let buffer =
                AVAudioPCMBuffer::initWithPCMFormat_frameCapacity(AVAudioPCMBuffer::alloc(), &format, frames)
                    .ok_or_else(|| anyhow!("audio buffer"))?;
            buffer.setFrameLength(frames);
            let channels = buffer.floatChannelData();
            if channels.is_null() {
                bail!("audio buffer has no float data");
            }
            std::ptr::copy_nonoverlapping(samples.as_ptr(), (*channels).as_ptr(), samples.len());
            request.appendAudioPCMBuffer(&buffer);
            request.endAudio();

            let (tx, rx) = crossbeam_channel::bounded::<Result<String, String>>(1);
            let handler = RcBlock::new(
                move |result: *mut SFSpeechRecognitionResult, error: *mut NSError| {
                    if let Some(e) = error.as_ref() {
                        // 1110: no speech detected; 301: cancelled.
                        let quiet = matches!(e.code(), 1110 | 301 | 203);
                        let _ = tx.try_send(if quiet {
                            Ok(String::new())
                        } else {
                            Err(e.localizedDescription().to_string())
                        });
                    } else if let Some(r) = result.as_ref()
                        && r.isFinal()
                    {
                        let _ = tx.try_send(Ok(r.bestTranscription().formattedString().to_string()));
                    }
                },
            );
            let task = recognizer.recognitionTaskWithRequest_resultHandler(&request, &handler);
            let out = rx.recv_timeout(Duration::from_secs(20));
            task.cancel();
            match out {
                Ok(Ok(text)) => Ok(text),
                Ok(Err(e)) => bail!("speech recognition: {e}"),
                Err(_) => bail!("speech recognition timed out"),
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod system {
    use anyhow::{bail, Result};
    pub fn authorize() -> Result<()> {
        bail!("on-device speech is only available on macOS; set [voice] engine = \"api\"")
    }
    pub fn transcribe(_: &[f32], _: u32, _: Option<&str>) -> Result<String> {
        bail!("on-device speech is only available on macOS")
    }
}

fn encode_wav(samples: &[f32], from_rate: u32) -> Result<Vec<u8>> {
    let resampled = resample(samples, from_rate.max(8000), TARGET_RATE);
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: TARGET_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cursor = std::io::Cursor::new(Vec::with_capacity(resampled.len() * 2 + 44));
    {
        let mut w = hound::WavWriter::new(&mut cursor, spec)?;
        for s in resampled {
            w.write_sample((s.clamp(-1.0, 1.0) * 32767.0) as i16)?;
        }
        w.finalize()?;
    }
    Ok(cursor.into_inner())
}

pub fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    let ratio = from as f64 / to as f64;
    let out_len = (input.len() as f64 / ratio).floor() as usize;
    (0..out_len)
        .map(|i| {
            let pos = i as f64 * ratio;
            let idx = pos.floor() as usize;
            let frac = (pos - idx as f64) as f32;
            let a = input[idx.min(input.len() - 1)];
            let b = input[(idx + 1).min(input.len() - 1)];
            a + (b - a) * frac
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_halves_length() {
        let v: Vec<f32> = (0..48000).map(|i| (i as f32 / 10.0).sin()).collect();
        let r = resample(&v, 48000, 16000);
        assert_eq!(r.len(), 16000);
    }

    #[test]
    fn wav_has_header() {
        let w = encode_wav(&[0.0; 1600], 16000).unwrap();
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(w.len(), 44 + 1600 * 2);
    }
}
