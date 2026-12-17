//! The Mac's sound, for the phone: songs, videos, any app's audio.
//!
//! ScreenCaptureKit hands over everything the Mac plays (it needs the same
//! Screen Recording permission the live feed already has). The app's own
//! sound is left out: the agent's voice goes to the phone on its own path,
//! and would otherwise play twice. Mono at 48 kHz: good enough for music,
//! about 100 KB a second.

#[cfg(target_os = "macos")]
mod mac {
    use std::sync::mpsc::sync_channel;
    use std::time::Duration;

    use block2::RcBlock;
    use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
    use objc2::rc::Retained;
    use objc2::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2::{AnyThread, DefinedClass, define_class, msg_send};
    use objc2_core_media::{CMSampleBuffer, CMTime};
    use objc2_foundation::{NSArray, NSError, NSObject};
    use objc2_screen_capture_kit::{
        SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamOutput, SCStreamOutputType,
    };

    pub const RATE: u32 = 48_000;

    type Sink = Box<dyn Fn(&[f32]) + Send + Sync>;

    pub struct Ivars {
        sink: Sink,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "OpenSkydiveMacSound"]
        #[ivars = Ivars]
        struct SoundOutput;

        unsafe impl NSObjectProtocol for SoundOutput {}

        unsafe impl SCStreamOutput for SoundOutput {
            #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
            #[allow(non_snake_case)]
            unsafe fn stream_didOutputSampleBuffer_ofType(
                &self,
                _stream: &SCStream,
                sample_buffer: &CMSampleBuffer,
                of_type: SCStreamOutputType,
            ) {
                if of_type != SCStreamOutputType::Audio {
                    return;
                }
                // One channel of 32-bit floats, back to back.
                let Some(block) = (unsafe { sample_buffer.data_buffer() }) else { return };
                let len = unsafe { block.data_length() };
                let mut samples = vec![0f32; len / 4];
                let dst = std::ptr::NonNull::new(samples.as_mut_ptr().cast()).expect("not null");
                if unsafe { block.copy_data_bytes(0, samples.len() * 4, dst) } == 0 {
                    (self.ivars().sink)(&samples);
                }
            }
        }
    );

    impl SoundOutput {
        fn new(sink: Sink) -> Retained<Self> {
            let this = Self::alloc().set_ivars(Ivars { sink });
            unsafe { msg_send![super(this), init] }
        }
    }

    /// The Mac's sound, flowing to `sink` until dropped.
    pub struct MacSound {
        stream: Retained<SCStream>,
        _output: Retained<SoundOutput>,
        _queue: DispatchRetained<DispatchQueue>,
    }

    fn wait<T>(
        what: &str,
        start: impl FnOnce(std::sync::mpsc::SyncSender<Result<T, String>>),
    ) -> anyhow::Result<T> {
        let (tx, rx) = sync_channel(1);
        start(tx);
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(r) => r.map_err(|e| anyhow::anyhow!("{what}: {e}")),
            Err(_) => anyhow::bail!("{what}: no answer from macOS"),
        }
    }

    impl MacSound {
        pub fn start(sink: impl Fn(&[f32]) + Send + Sync + 'static) -> anyhow::Result<Self> {
            let content: Retained<SCShareableContent> = wait("listing displays", |tx| {
                let handler = RcBlock::new(move |c: *mut SCShareableContent, e: *mut NSError| {
                    let r = if !e.is_null() {
                        Err(unsafe { &*e }.localizedDescription().to_string())
                    } else {
                        unsafe { Retained::retain(c) }.ok_or_else(|| "nothing shareable".to_string())
                    };
                    let _ = tx.send(r);
                });
                unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };
            })?;
            let display = unsafe { content.displays() }
                .firstObject()
                .ok_or_else(|| anyhow::anyhow!("no display to take the sound from"))?;
            unsafe {
                let filter = SCContentFilter::initWithDisplay_excludingWindows(
                    SCContentFilter::alloc(),
                    &display,
                    &NSArray::new(),
                );
                let cfg = SCStreamConfiguration::new();
                cfg.setCapturesAudio(true);
                cfg.setSampleRate(RATE as isize);
                cfg.setChannelCount(1);
                cfg.setExcludesCurrentProcessAudio(true);
                // The picture isn't wanted: keep it tiny and rare.
                cfg.setWidth(2);
                cfg.setHeight(2);
                cfg.setMinimumFrameInterval(CMTime::new(1, 1));
                let stream = SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &filter, &cfg, None);
                let output = SoundOutput::new(Box::new(sink));
                let queue = DispatchQueue::new("OpenSkydiveMacSound", DispatchQueueAttr::SERIAL);
                let proto: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(&*output);
                stream
                    .addStreamOutput_type_sampleHandlerQueue_error(proto, SCStreamOutputType::Audio, Some(&queue))
                    .map_err(|e| anyhow::anyhow!("macOS refused the sound: {}", e.localizedDescription()))?;
                wait("starting the sound", |tx| {
                    let handler = RcBlock::new(move |e: *mut NSError| {
                        let _ = tx.send(if e.is_null() { Ok(()) } else { Err((*e).localizedDescription().to_string()) });
                    });
                    stream.startCaptureWithCompletionHandler(Some(&handler));
                })?;
                Ok(Self { stream, _output: output, _queue: queue })
            }
        }
    }

    impl Drop for MacSound {
        fn drop(&mut self) {
            unsafe { self.stream.stopCaptureWithCompletionHandler(None) };
        }
    }
}

#[cfg(target_os = "macos")]
pub use mac::{MacSound, RATE};

#[cfg(test)]
mod tests {
    /// Plays a sound with `afplay` and checks it comes through. Needs Screen
    /// Recording permission for the test binary, and makes a sound: by hand.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn hears_what_the_mac_plays() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};
        let n = Arc::new(AtomicU64::new(0));
        let loud = Arc::new(AtomicU64::new(0));
        let (n2, l2) = (n.clone(), loud.clone());
        let s = super::MacSound::start(move |x| {
            n2.fetch_add(x.len() as u64, Ordering::SeqCst);
            if x.iter().any(|v| v.abs() > 0.05) {
                l2.fetch_add(1, Ordering::SeqCst);
            }
        })
        .expect("sound capture");
        let _ = std::process::Command::new("/usr/bin/afplay").arg("/System/Library/Sounds/Glass.aiff").status();
        std::thread::sleep(std::time::Duration::from_millis(500));
        drop(s);
        eprintln!("samples {}, loud chunks {}", n.load(Ordering::SeqCst), loud.load(Ordering::SeqCst));
        assert!(n.load(Ordering::SeqCst) > 24_000, "about a second of sound arrived");
    }
}
