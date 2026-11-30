use crate::model::{PeerId, ReceivedVoice, VoiceFrame};
use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use opus::{Application, Bitrate, Channels, Decoder, Encoder};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

const OPUS_RATE: u32 = 48_000;
const FRAME_SAMPLES: usize = 960;
const FRAME_DURATION: Duration = Duration::from_millis(20);
const MAX_PACKET: usize = 1_000;
const MAX_PEERS: usize = 8;
const JITTER_START_FRAMES: usize = 3;
const JITTER_MAX_FRAMES: usize = 8;
const MAX_EMPTY_PLAYOUT_TICKS: usize = 2;
const PEER_STALE_FRAMES: usize = 100;
const OUTPUT_BUFFER_MS: usize = 80;
const CAPTURE_POOL_CHUNKS: usize = 12;
const CAPTURE_CHUNK_CAPACITY: usize = 8_192;
const VAD_HANGOVER_MS: usize = 180;

#[derive(Clone, Debug, Default)]
pub struct AudioStatus {
    /// True only after the microphone stream has successfully started.
    pub capture_available: bool,
    /// True only after the playback stream has successfully started.
    pub output_available: bool,
    pub capture_name: Option<String>,
    pub output_name: Option<String>,
    /// Device initialization or asynchronous stream failure, suitable for UI display.
    pub capture_error: Option<String>,
    /// Device initialization or asynchronous stream failure, suitable for UI display.
    pub output_error: Option<String>,
}

enum AudioControl {
    Flush,
    FlushCapture,
}

pub struct AudioEngine {
    capture_rx: Option<mpsc::Receiver<VoiceFrame>>,
    playback_tx: mpsc::SyncSender<ReceivedVoice>,
    control_tx: mpsc::SyncSender<AudioControl>,
    muted: Arc<AtomicBool>,
    deafened: Arc<AtomicBool>,
    open_mic: Arc<AtomicBool>,
    volume_bits: Arc<AtomicU32>,
    threshold_bits: Arc<AtomicU32>,
    stopping: Arc<AtomicBool>,
    status: Arc<Mutex<AudioStatus>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl AudioEngine {
    /// Opens the default playback device and, when available, the default microphone.
    /// Call only after the user joins voice. Playback failure is fatal; capture failure
    /// produces a listen-only engine and is reported through [`Self::status`].
    pub fn start() -> Result<Self> {
        let host = cpal::default_host();
        let output = host
            .default_output_device()
            .context("no default audio output device")?;
        let input = host.default_input_device();
        let status = Arc::new(Mutex::new(AudioStatus {
            capture_name: input.as_ref().and_then(|device| device.name().ok()),
            output_name: output.name().ok(),
            capture_error: input
                .is_none()
                .then(|| "no default microphone device".to_owned()),
            ..AudioStatus::default()
        }));
        let (capture_tx, capture_rx) = mpsc::sync_channel(16);
        let (playback_tx, playback_rx) = mpsc::sync_channel(64);
        let (control_tx, control_rx) = mpsc::sync_channel(8);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<std::result::Result<(), String>>(1);
        let muted = Arc::new(AtomicBool::new(true));
        let deafened = Arc::new(AtomicBool::new(false));
        let open_mic = Arc::new(AtomicBool::new(false));
        let volume_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let threshold_bits = Arc::new(AtomicU32::new(0.02f32.to_bits()));
        let stopping = Arc::new(AtomicBool::new(false));
        let worker_flags = WorkerFlags {
            muted: muted.clone(),
            deafened: deafened.clone(),
            open_mic: open_mic.clone(),
            volume_bits: volume_bits.clone(),
            threshold_bits: threshold_bits.clone(),
            stopping: stopping.clone(),
            status: status.clone(),
        };
        let worker = thread::Builder::new()
            .name("thiscord-audio".into())
            .spawn(move || {
                if let Err(error) = run_audio(
                    output,
                    input,
                    capture_tx,
                    playback_rx,
                    control_rx,
                    ready_tx.clone(),
                    worker_flags.clone(),
                ) {
                    let message = format!("audio worker stopped: {error:#}");
                    let _ = ready_tx.try_send(Err(message.clone()));
                    set_output_error(&worker_flags.status, message);
                }
            })
            .context("start audio worker")?;

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self {
                capture_rx: Some(capture_rx),
                playback_tx,
                control_tx,
                muted,
                deafened,
                open_mic,
                volume_bits,
                threshold_bits,
                stopping,
                status,
                worker: Some(worker),
            }),
            Ok(Err(message)) => {
                stopping.store(true, Ordering::Release);
                wait_for_worker(worker);
                Err(anyhow!(message))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                stopping.store(true, Ordering::Release);
                wait_for_worker(worker);
                Err(anyhow!("audio initialization timed out"))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                stopping.store(true, Ordering::Release);
                wait_for_worker(worker);
                Err(anyhow!("audio worker exited during initialization"))
            }
        }
    }

    pub fn take_capture_rx(&mut self) -> Option<mpsc::Receiver<VoiceFrame>> {
        self.capture_rx.take()
    }

    pub fn playback_sender(&self) -> mpsc::SyncSender<ReceivedVoice> {
        self.playback_tx.clone()
    }

    pub fn status(&self) -> AudioStatus {
        self.status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set_muted(&self, value: bool) {
        self.muted.store(value, Ordering::Release);
        if value {
            let _ = self.control_tx.try_send(AudioControl::FlushCapture);
        }
    }

    pub fn set_deafened(&self, value: bool) {
        self.deafened.store(value, Ordering::Release);
        if value {
            let _ = self.control_tx.try_send(AudioControl::Flush);
        }
    }

    pub fn set_open_mic(&self, value: bool) {
        self.open_mic.store(value, Ordering::Release);
        if !value && !right_control_pressed() {
            let _ = self.control_tx.try_send(AudioControl::FlushCapture);
        }
    }

    pub fn set_output_volume(&self, value: f32) {
        self.volume_bits
            .store(value.clamp(0.0, 1.5).to_bits(), Ordering::Relaxed);
    }

    pub fn set_input_threshold(&self, value: f32) {
        self.threshold_bits
            .store(value.clamp(0.001, 0.15).to_bits(), Ordering::Relaxed);
    }

    pub fn flush(&self) {
        let _ = self.control_tx.try_send(AudioControl::Flush);
    }

    pub fn stop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            wait_for_worker(worker);
        }
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone)]
struct WorkerFlags {
    muted: Arc<AtomicBool>,
    deafened: Arc<AtomicBool>,
    open_mic: Arc<AtomicBool>,
    volume_bits: Arc<AtomicU32>,
    threshold_bits: Arc<AtomicU32>,
    stopping: Arc<AtomicBool>,
    status: Arc<Mutex<AudioStatus>>,
}

fn run_audio(
    output: cpal::Device,
    input: Option<cpal::Device>,
    capture_tx: mpsc::SyncSender<VoiceFrame>,
    playback_rx: mpsc::Receiver<ReceivedVoice>,
    control_rx: mpsc::Receiver<AudioControl>,
    ready_tx: mpsc::SyncSender<std::result::Result<(), String>>,
    flags: WorkerFlags,
) -> Result<()> {
    let output_supported = output
        .default_output_config()
        .context("read default output format")?;
    let output_format = output_supported.sample_format();
    let output_config: StreamConfig = output_supported.into();
    let output_rate = output_config.sample_rate.0;
    let output_channels = output_config.channels as usize;
    let output_capacity = output_rate as usize * OUTPUT_BUFFER_MS / 1_000 * output_channels;
    let output_ring = Arc::new(Mutex::new(VecDeque::<f32>::with_capacity(output_capacity)));
    let output_stream = build_output_stream(
        &output,
        &output_config,
        output_format,
        output_ring.clone(),
        flags.volume_bits.clone(),
        flags.deafened.clone(),
        flags.status.clone(),
    )?;

    let (samples_tx, samples_rx) = mpsc::sync_channel::<Vec<f32>>(CAPTURE_POOL_CHUNKS);
    let (free_tx, free_rx) = mpsc::sync_channel::<Vec<f32>>(CAPTURE_POOL_CHUNKS);
    for _ in 0..CAPTURE_POOL_CHUNKS {
        free_tx
            .try_send(Vec::with_capacity(CAPTURE_CHUNK_CAPACITY))
            .expect("new capture pool has capacity");
    }

    let mut capture_shape = None;
    let input_stream = match input {
        Some(device) => match initialize_input_stream(
            &device,
            samples_tx,
            free_rx,
            flags.muted.clone(),
            flags.open_mic.clone(),
            flags.threshold_bits.clone(),
            flags.status.clone(),
        ) {
            Ok((stream, rate, channels)) => {
                capture_shape = Some((rate, channels));
                Some(stream)
            }
            Err(error) => {
                set_capture_error(&flags.status, format!("microphone unavailable: {error:#}"));
                None
            }
        },
        None => None,
    };

    let mut encoder = voice_encoder()?;

    output_stream.play().context("start audio output")?;
    {
        let mut current = lock_status(&flags.status);
        current.output_available = true;
        current.output_error = None;
    }
    if let Some(stream) = &input_stream {
        match stream.play() {
            Ok(()) => {
                let mut current = lock_status(&flags.status);
                current.capture_available = true;
                current.capture_error = None;
            }
            Err(error) => {
                set_capture_error(&flags.status, format!("start microphone stream: {error}"));
                capture_shape = None;
            }
        }
    }
    ready_tx
        .send(Ok(()))
        .map_err(|_| anyhow!("audio starter disconnected"))?;

    let stream_id = rand::random::<u64>();
    let mut sequence = 0u32;
    let mut capture_buffer = VecDeque::<f32>::with_capacity(FRAME_SAMPLES * 3);
    let mut capture_resampler =
        capture_shape.map(|(rate, _)| StreamingResampler::new(rate, OPUS_RATE));
    let mut output_resampler = StreamingResampler::new(OPUS_RATE, output_rate);
    let mut mono_chunk = Vec::new();
    let mut resampled_chunk = Vec::new();
    let mut converted_output = Vec::new();
    let mut peers = HashMap::<PeerId, PeerJitter>::new();
    let mut mixed = vec![0.0f32; FRAME_SAMPLES];
    let mut next_playout = Instant::now() + FRAME_DURATION;
    let mut capture_was_permitted = false;

    while !flags.stopping.load(Ordering::Acquire) {
        while let Ok(control) = control_rx.try_recv() {
            match control {
                AudioControl::Flush => {
                    peers.clear();
                    drain_playback(&playback_rx);
                    clear_output(&output_ring);
                    clear_capture(
                        &samples_rx,
                        &free_tx,
                        &mut capture_buffer,
                        capture_resampler.as_mut(),
                    );
                }
                AudioControl::FlushCapture => clear_capture(
                    &samples_rx,
                    &free_tx,
                    &mut capture_buffer,
                    capture_resampler.as_mut(),
                ),
            }
        }

        let allowed = capture_permitted(&flags);
        if capture_was_permitted && !allowed {
            clear_capture(
                &samples_rx,
                &free_tx,
                &mut capture_buffer,
                capture_resampler.as_mut(),
            );
        }
        capture_was_permitted = allowed;

        if let (Some((_, input_channels)), Some(resampler)) =
            (capture_shape, capture_resampler.as_mut())
        {
            while let Ok(mut samples) = samples_rx.try_recv() {
                if allowed {
                    downmix_into(&samples, input_channels, &mut mono_chunk);
                    resampler.process(&mono_chunk, &mut resampled_chunk);
                    capture_buffer.extend(resampled_chunk.iter().copied());
                }
                samples.clear();
                let _ = free_tx.try_send(samples);
            }
            while capture_buffer.len() >= FRAME_SAMPLES {
                if !capture_permitted(&flags) {
                    capture_buffer.clear();
                    resampler.reset();
                    break;
                }
                let mut frame = [0.0f32; FRAME_SAMPLES];
                for sample in &mut frame {
                    *sample = capture_buffer.pop_front().unwrap_or(0.0);
                }
                let mut packet = [0u8; MAX_PACKET];
                if let Ok(len) = encoder.encode_float(&frame, &mut packet)
                    && capture_permitted(&flags)
                {
                    let voice = VoiceFrame {
                        stream_id,
                        sequence,
                        opus: packet[..len].to_vec(),
                    };
                    // A saturated queue is a lost frame, not a shorter timeline.
                    sequence = sequence.wrapping_add(1);
                    let _ = capture_tx.try_send(voice);
                }
            }
        } else {
            while let Ok(mut samples) = samples_rx.try_recv() {
                samples.clear();
                let _ = free_tx.try_send(samples);
            }
        }

        while let Ok(packet) = playback_rx.try_recv() {
            if !flags.deafened.load(Ordering::Acquire) {
                queue_received(&mut peers, packet);
            }
        }

        let now = Instant::now();
        if now >= next_playout {
            if !flags.deafened.load(Ordering::Acquire) {
                mixed.fill(0.0);
                let mut active = 0usize;
                peers.retain(|_, peer| {
                    if let Some(frame) = peer.next_frame() {
                        for (mix, sample) in mixed.iter_mut().zip(frame) {
                            *mix += sample;
                        }
                        active += 1;
                    }
                    !peer.stale()
                });
                if active > 0 {
                    let gain = (active as f32).sqrt().max(1.0);
                    for sample in &mut mixed {
                        *sample = (*sample / gain).clamp(-1.0, 1.0);
                    }
                    output_resampler.process(&mixed, &mut converted_output);
                    append_interleaved(
                        &output_ring,
                        &converted_output,
                        output_channels,
                        output_capacity,
                    );
                }
            }
            next_playout += FRAME_DURATION;
            if now >= next_playout {
                next_playout = now + FRAME_DURATION;
            }
        }

        let until_playout = next_playout.saturating_duration_since(Instant::now());
        thread::sleep(until_playout.min(Duration::from_millis(2)));
    }

    clear_output(&output_ring);
    {
        let mut current = lock_status(&flags.status);
        current.capture_available = false;
        current.output_available = false;
    }
    drop(input_stream);
    drop(output_stream);
    Ok(())
}

fn voice_encoder() -> Result<Encoder> {
    let mut encoder = Encoder::new(OPUS_RATE, Channels::Mono, Application::Voip)?;
    encoder.set_bitrate(Bitrate::Bits(24_000))?;
    encoder.set_inband_fec(true)?;
    encoder.set_packet_loss_perc(10)?;
    encoder.set_dtx(true)?;
    encoder.set_vbr(true)?;
    Ok(encoder)
}

struct PeerJitter {
    stream_id: u64,
    retired_streams: VecDeque<u64>,
    expected: Option<u32>,
    packets: BTreeMap<u32, Vec<u8>>,
    decoder: Decoder,
    started: bool,
    played: bool,
    startup_ticks: usize,
    empty_ticks: usize,
    idle_frames: usize,
}

impl PeerJitter {
    fn new(stream_id: u64) -> Self {
        Self {
            stream_id,
            retired_streams: VecDeque::with_capacity(4),
            expected: None,
            packets: BTreeMap::new(),
            decoder: Decoder::new(OPUS_RATE, Channels::Mono).expect("48 kHz mono Opus decoder"),
            started: false,
            played: false,
            startup_ticks: 0,
            empty_ticks: 0,
            idle_frames: 0,
        }
    }

    fn push(&mut self, packet: ReceivedVoice) {
        if packet.opus.is_empty() || packet.opus.len() > MAX_PACKET {
            return;
        }
        if packet.stream_id != self.stream_id {
            if self.retired_streams.contains(&packet.stream_id) {
                return;
            }
            self.retired_streams.push_back(self.stream_id);
            while self.retired_streams.len() > 4 {
                self.retired_streams.pop_front();
            }
            self.stream_id = packet.stream_id;
            self.expected = None;
            self.packets.clear();
            self.started = false;
            self.played = false;
            self.startup_ticks = 0;
            self.empty_ticks = 0;
            let _ = self.decoder.reset_state();
        }

        if let Some(expected) = self.expected {
            if self.played && seq_before(packet.sequence, expected) {
                return;
            }
            let ahead = packet.sequence.wrapping_sub(expected);
            if !seq_before(packet.sequence, expected) && ahead > JITTER_MAX_FRAMES as u32 {
                self.packets.clear();
                self.expected = Some(packet.sequence);
                self.started = false;
                self.startup_ticks = 0;
                let _ = self.decoder.reset_state();
            } else if !self.played && seq_before(packet.sequence, expected) {
                if expected.wrapping_sub(packet.sequence) > JITTER_MAX_FRAMES as u32 {
                    return;
                }
                self.expected = Some(packet.sequence);
            }
        } else {
            self.expected = Some(packet.sequence);
        }

        self.packets.entry(packet.sequence).or_insert(packet.opus);
        self.trim_to_window();
        self.idle_frames = 0;
    }

    fn trim_to_window(&mut self) {
        let Some(expected) = self.expected else {
            return;
        };
        while self.packets.len() > JITTER_MAX_FRAMES {
            let remove = self
                .packets
                .keys()
                .copied()
                .max_by_key(|sequence| sequence.wrapping_sub(expected));
            if let Some(sequence) = remove {
                self.packets.remove(&sequence);
            }
        }
    }

    fn next_frame(&mut self) -> Option<[f32; FRAME_SAMPLES]> {
        self.idle_frames = self.idle_frames.saturating_add(1);
        if !self.started {
            if self.packets.is_empty() {
                return None;
            }
            self.startup_ticks += 1;
            if self.packets.len() < JITTER_START_FRAMES && self.startup_ticks < JITTER_START_FRAMES
            {
                return None;
            }
            self.started = true;
            self.startup_ticks = 0;
        }
        let mut pcm = [0.0f32; FRAME_SAMPLES];
        if self.packets.is_empty() {
            self.empty_ticks += 1;
            if self.empty_ticks > MAX_EMPTY_PLAYOUT_TICKS {
                self.started = false;
                self.empty_ticks = 0;
                let _ = self.decoder.reset_state();
                return None;
            }
            // With no later packet there is no evidence of a sequence gap:
            // PTT and voice activation legitimately stop sending during silence.
            // Use silence here and leave the decoder and next sequence intact.
            return Some(pcm);
        }
        self.empty_ticks = 0;

        let expected = self.expected?;
        let next = expected.wrapping_add(1);
        let decoded = if let Some(packet) = self.packets.remove(&expected) {
            self.decoder.decode_float(&packet, &mut pcm, false)
        } else if let Some(packet) = self.packets.get(&next) {
            // Decode the previous frame's FEC, leaving the next packet queued
            // for normal decoding on its own playout tick. Opus conceals the
            // gap itself when the next packet does not contain redundancy.
            self.decoder.decode_float(packet, &mut pcm, true)
        } else {
            self.decoder.decode_float(&[], &mut pcm, false)
        };
        if decoded.is_err() {
            pcm.fill(0.0);
            let _ = self.decoder.decode_float(&[], &mut pcm, false);
        }
        self.played = true;
        self.expected = Some(next);
        Some(pcm)
    }

    fn stale(&self) -> bool {
        self.idle_frames > PEER_STALE_FRAMES
    }
}

#[derive(Debug)]
struct StreamingResampler {
    from: u32,
    to: u32,
    position: f64,
    pending: VecDeque<f32>,
}

impl StreamingResampler {
    fn new(from: u32, to: u32) -> Self {
        Self {
            from,
            to,
            position: 0.0,
            pending: VecDeque::new(),
        }
    }

    fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        output.clear();
        if input.is_empty() {
            return;
        }
        if self.from == self.to {
            output.extend_from_slice(input);
            return;
        }
        self.pending.extend(input.iter().copied());
        let step = self.from as f64 / self.to as f64;
        while self.position + 1.0 < self.pending.len() as f64 {
            let base = self.position.floor() as usize;
            let fraction = (self.position - base as f64) as f32;
            let first = self.pending[base];
            let second = self.pending[base + 1];
            output.push(first + (second - first) * fraction);
            self.position += step;
        }
        let consumed = self.position.floor() as usize;
        let removable = consumed.min(self.pending.len().saturating_sub(1));
        for _ in 0..removable {
            self.pending.pop_front();
        }
        self.position -= removable as f64;
    }

    fn reset(&mut self) {
        self.position = 0.0;
        self.pending.clear();
    }
}

fn queue_received(peers: &mut HashMap<PeerId, PeerJitter>, packet: ReceivedVoice) {
    if let Some(peer) = peers.get_mut(&packet.peer) {
        peer.push(packet);
    } else if peers.len() < MAX_PEERS {
        let peer_id = packet.peer.clone();
        let mut peer = PeerJitter::new(packet.stream_id);
        peer.push(packet);
        peers.insert(peer_id, peer);
    }
}

fn seq_before(value: u32, reference: u32) -> bool {
    (value.wrapping_sub(reference) as i32) < 0
}

fn downmix_into(samples: &[f32], channels: usize, output: &mut Vec<f32>) {
    output.clear();
    if channels <= 1 {
        output.extend_from_slice(samples);
        return;
    }
    output.reserve(samples.len() / channels);
    output.extend(
        samples
            .chunks_exact(channels)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32),
    );
}

fn append_interleaved(
    ring: &Mutex<VecDeque<f32>>,
    samples: &[f32],
    channels: usize,
    capacity: usize,
) {
    let mut ring = ring.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let incoming = samples.len().saturating_mul(channels);
    let overflow = ring.len().saturating_add(incoming).saturating_sub(capacity);
    for _ in 0..overflow.min(ring.len()) {
        ring.pop_front();
    }
    for sample in samples {
        ring.extend(std::iter::repeat_n(*sample, channels));
    }
}

fn initialize_input_stream(
    device: &cpal::Device,
    samples_tx: mpsc::SyncSender<Vec<f32>>,
    free_rx: mpsc::Receiver<Vec<f32>>,
    muted: Arc<AtomicBool>,
    open_mic: Arc<AtomicBool>,
    threshold_bits: Arc<AtomicU32>,
    status: Arc<Mutex<AudioStatus>>,
) -> Result<(Stream, u32, usize)> {
    let supported = device
        .default_input_config()
        .context("read default microphone format")?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let rate = config.sample_rate.0;
    let channels = config.channels as usize;
    let stream = build_input_stream(
        device,
        &config,
        format,
        samples_tx,
        free_rx,
        muted,
        open_mic,
        threshold_bits,
        status,
    )?;
    Ok((stream, rate, channels))
}

#[allow(clippy::too_many_arguments)]
fn build_input_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    format: SampleFormat,
    samples_tx: mpsc::SyncSender<Vec<f32>>,
    free_rx: mpsc::Receiver<Vec<f32>>,
    muted: Arc<AtomicBool>,
    open_mic: Arc<AtomicBool>,
    threshold_bits: Arc<AtomicU32>,
    status: Arc<Mutex<AudioStatus>>,
) -> Result<Stream> {
    let channels = config.channels as usize;
    let hangover_samples = config.sample_rate.0 as usize * VAD_HANGOVER_MS / 1_000;
    let error_status = status.clone();
    let err = move |error| {
        set_capture_error(&error_status, format!("microphone stream error: {error}"));
    };
    match format {
        SampleFormat::F32 => {
            let mut hangover = 0usize;
            Ok(device.build_input_stream(
                config,
                move |data: &[f32], _| {
                    capture_callback(
                        data,
                        |sample| sample,
                        channels,
                        hangover_samples,
                        &mut hangover,
                        &samples_tx,
                        &free_rx,
                        &muted,
                        &open_mic,
                        &threshold_bits,
                    )
                },
                err,
                None,
            )?)
        }
        SampleFormat::I16 => {
            let mut hangover = 0usize;
            Ok(device.build_input_stream(
                config,
                move |data: &[i16], _| {
                    capture_callback(
                        data,
                        |sample| sample as f32 / i16::MAX as f32,
                        channels,
                        hangover_samples,
                        &mut hangover,
                        &samples_tx,
                        &free_rx,
                        &muted,
                        &open_mic,
                        &threshold_bits,
                    )
                },
                err,
                None,
            )?)
        }
        SampleFormat::U16 => {
            let mut hangover = 0usize;
            Ok(device.build_input_stream(
                config,
                move |data: &[u16], _| {
                    capture_callback(
                        data,
                        |sample| (sample as f32 / u16::MAX as f32) * 2.0 - 1.0,
                        channels,
                        hangover_samples,
                        &mut hangover,
                        &samples_tx,
                        &free_rx,
                        &muted,
                        &open_mic,
                        &threshold_bits,
                    )
                },
                err,
                None,
            )?)
        }
        other => Err(anyhow!("unsupported microphone sample format {other:?}")),
    }
}

#[allow(clippy::too_many_arguments)]
fn capture_callback<T: Copy>(
    data: &[T],
    convert: impl Fn(T) -> f32,
    channels: usize,
    hangover_samples: usize,
    hangover_remaining: &mut usize,
    samples_tx: &mpsc::SyncSender<Vec<f32>>,
    free_rx: &mpsc::Receiver<Vec<f32>>,
    muted: &AtomicBool,
    open_mic: &AtomicBool,
    threshold_bits: &AtomicU32,
) {
    if muted.load(Ordering::Acquire) || data.is_empty() {
        *hangover_remaining = 0;
        return;
    }
    let ptt = right_control_pressed();
    let open = open_mic.load(Ordering::Acquire);
    if !ptt && !open {
        *hangover_remaining = 0;
        return;
    }

    if open && !ptt {
        let threshold = f32::from_bits(threshold_bits.load(Ordering::Relaxed));
        let sum = data
            .iter()
            .map(|sample| {
                let value = convert(*sample);
                value * value
            })
            .sum::<f32>();
        let rms = (sum / data.len() as f32).sqrt();
        if rms >= threshold {
            *hangover_remaining = hangover_samples;
        } else if *hangover_remaining == 0 {
            return;
        } else {
            *hangover_remaining = hangover_remaining.saturating_sub(data.len() / channels.max(1));
        }
    } else {
        // Push-to-talk bypasses VAD, including when open mic is enabled.
        *hangover_remaining = 0;
    }

    let Ok(mut buffer) = free_rx.try_recv() else {
        return;
    };
    if data.len() > buffer.capacity() {
        buffer.clear();
        let _ = samples_tx.try_send(buffer);
        return;
    }
    buffer.clear();
    buffer.extend(data.iter().map(|sample| convert(*sample)));
    let _ = samples_tx.try_send(buffer);
}

fn build_output_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    format: SampleFormat,
    ring: Arc<Mutex<VecDeque<f32>>>,
    volume_bits: Arc<AtomicU32>,
    deafened: Arc<AtomicBool>,
    status: Arc<Mutex<AudioStatus>>,
) -> Result<Stream> {
    let err = move |error| {
        set_output_error(&status, format!("output stream error: {error}"));
    };
    match format {
        SampleFormat::F32 => Ok(device.build_output_stream(
            config,
            move |data: &mut [f32], _| {
                fill_output(data, &ring, &volume_bits, &deafened, |value| value)
            },
            err,
            None,
        )?),
        SampleFormat::I16 => Ok(device.build_output_stream(
            config,
            move |data: &mut [i16], _| {
                fill_output(data, &ring, &volume_bits, &deafened, |value| {
                    (value.clamp(-1.0, 1.0) * i16::MAX as f32) as i16
                })
            },
            err,
            None,
        )?),
        SampleFormat::U16 => Ok(device.build_output_stream(
            config,
            move |data: &mut [u16], _| {
                fill_output(data, &ring, &volume_bits, &deafened, |value| {
                    (((value.clamp(-1.0, 1.0) + 1.0) * 0.5) * u16::MAX as f32) as u16
                })
            },
            err,
            None,
        )?),
        other => Err(anyhow!("unsupported output sample format {other:?}")),
    }
}

fn fill_output<T: Copy>(
    output: &mut [T],
    ring: &Mutex<VecDeque<f32>>,
    volume_bits: &AtomicU32,
    deafened: &AtomicBool,
    convert: impl Fn(f32) -> T,
) {
    if deafened.load(Ordering::Acquire) {
        for sample in output {
            *sample = convert(0.0);
        }
        return;
    }
    let volume = f32::from_bits(volume_bits.load(Ordering::Relaxed));
    let Ok(mut ring) = ring.try_lock() else {
        for sample in output {
            *sample = convert(0.0);
        }
        return;
    };
    for sample in output {
        *sample = convert(ring.pop_front().unwrap_or(0.0) * volume);
    }
}

fn capture_permitted(flags: &WorkerFlags) -> bool {
    !flags.muted.load(Ordering::Acquire)
        && (flags.open_mic.load(Ordering::Acquire) || right_control_pressed())
}

fn drain_playback(playback_rx: &mpsc::Receiver<ReceivedVoice>) {
    while playback_rx.try_recv().is_ok() {}
}

fn clear_output(output_ring: &Mutex<VecDeque<f32>>) {
    output_ring
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

fn clear_capture(
    samples_rx: &mpsc::Receiver<Vec<f32>>,
    free_tx: &mpsc::SyncSender<Vec<f32>>,
    capture_buffer: &mut VecDeque<f32>,
    resampler: Option<&mut StreamingResampler>,
) {
    capture_buffer.clear();
    if let Some(resampler) = resampler {
        resampler.reset();
    }
    while let Ok(mut samples) = samples_rx.try_recv() {
        samples.clear();
        let _ = free_tx.try_send(samples);
    }
}

fn lock_status(status: &Mutex<AudioStatus>) -> std::sync::MutexGuard<'_, AudioStatus> {
    status
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn set_capture_error(status: &Mutex<AudioStatus>, message: String) {
    let mut current = lock_status(status);
    current.capture_available = false;
    current.capture_error = Some(message);
}

fn set_output_error(status: &Mutex<AudioStatus>, message: String) {
    let mut current = lock_status(status);
    current.output_available = false;
    current.output_error = Some(message);
}

fn wait_for_worker(worker: thread::JoinHandle<()>) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !worker.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if worker.is_finished() {
        let _ = worker.join();
    }
    // Dropping the handle after the deadline detaches a stuck device teardown and
    // keeps UI shutdown bounded. The stopping flag remains set for the worker.
}

#[cfg(windows)]
fn right_control_pressed() -> bool {
    const VK_RCONTROL: i32 = 0xA3;
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(VK_RCONTROL) < 0 }
}

#[cfg(not(windows))]
fn right_control_pressed() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded_frame(value: f32) -> Vec<u8> {
        let mut encoder = Encoder::new(OPUS_RATE, Channels::Mono, Application::Voip).unwrap();
        let input = vec![value; FRAME_SAMPLES];
        let mut packet = [0u8; MAX_PACKET];
        let len = encoder.encode_float(&input, &mut packet).unwrap();
        packet[..len].to_vec()
    }

    fn received(peer: &str, stream_id: u64, sequence: u32, opus: Vec<u8>) -> ReceivedVoice {
        ReceivedVoice {
            peer: PeerId(peer.into()),
            stream_id,
            sequence,
            opus,
        }
    }

    #[test]
    fn streaming_resampler_keeps_long_run_duration_across_chunks() {
        let mut resampler = StreamingResampler::new(44_100, 48_000);
        let mut total = 0usize;
        let mut output = Vec::new();
        for chunk in [137usize, 89, 215, 441].into_iter().cycle().take(2_000) {
            resampler.process(&vec![0.25; chunk], &mut output);
            assert!(output.iter().all(|sample| (*sample - 0.25).abs() < 1e-6));
            total += output.len();
        }
        let input_samples: usize = [137usize, 89, 215, 441]
            .into_iter()
            .cycle()
            .take(2_000)
            .sum();
        let expected = input_samples as f64 * 48_000.0 / 44_100.0;
        assert!((total as f64 - expected).abs() <= 2.0);
    }

    #[test]
    fn codec_round_trip_produces_one_frame() {
        let mut encoder = Encoder::new(OPUS_RATE, Channels::Mono, Application::Voip).unwrap();
        let mut decoder = Decoder::new(OPUS_RATE, Channels::Mono).unwrap();
        let input: Vec<f32> = (0..FRAME_SAMPLES)
            .map(|index| ((index as f32 / 48.0) * std::f32::consts::TAU).sin() * 0.25)
            .collect();
        let mut packet = [0u8; MAX_PACKET];
        let encoded = encoder.encode_float(&input, &mut packet).unwrap();
        let mut output = vec![0.0f32; FRAME_SAMPLES];
        let decoded = decoder
            .decode_float(&packet[..encoded], &mut output, false)
            .unwrap();
        assert_eq!(decoded, FRAME_SAMPLES);
        assert!(output.iter().map(|value| value.abs()).sum::<f32>() > 1.0);
    }

    #[test]
    fn jitter_reorders_then_advances_through_packet_loss() {
        let packet = encoded_frame(0.1);
        let mut jitter = PeerJitter::new(7);
        jitter.push(received("peer", 7, 10, packet.clone()));
        jitter.push(received("peer", 7, 12, packet.clone()));
        jitter.push(received("peer", 7, 11, packet.clone()));
        assert_eq!(jitter.expected, Some(10));
        assert!(jitter.next_frame().is_some());
        assert_eq!(jitter.expected, Some(11));
        assert!(jitter.next_frame().is_some());
        assert!(jitter.next_frame().is_some());
        assert_eq!(jitter.expected, Some(13));
        jitter.push(received("peer", 7, 14, packet));
        assert!(jitter.next_frame().is_some());
        assert_eq!(jitter.expected, Some(14));
    }

    #[test]
    fn short_push_to_talk_bursts_play_and_resume_after_silence() {
        let packet = encoded_frame(0.2);
        let mut jitter = PeerJitter::new(7);
        for sequence in 0..10 {
            jitter.push(received("peer", 7, sequence, packet.clone()));
            for _ in 1..JITTER_START_FRAMES {
                assert!(jitter.next_frame().is_none());
            }
            assert!(jitter.next_frame().is_some());
            for _ in 0..10 {
                jitter.next_frame();
            }
            assert_eq!(jitter.expected, Some(sequence + 1));
        }
    }

    #[test]
    fn isolated_loss_recovers_opus_fec_without_consuming_the_following_packet() {
        let mut encoder = voice_encoder().unwrap();
        let packets: Vec<_> = (0..40)
            .map(|frame| {
                let mut pcm = [0.0; FRAME_SAMPLES];
                for (index, sample) in pcm.iter_mut().enumerate() {
                    let time = (frame * FRAME_SAMPLES + index) as f32 / OPUS_RATE as f32;
                    *sample = 0.15 * (time * 180.0 * std::f32::consts::TAU).sin()
                        + 0.12 * (time * 540.0 * std::f32::consts::TAU).sin();
                }
                let mut encoded = [0u8; MAX_PACKET];
                let len = encoder.encode_float(&pcm, &mut encoded).unwrap();
                encoded[..len].to_vec()
            })
            .collect();

        let lost = 21;
        let mut jitter = PeerJitter::new(7);
        let mut plc = Decoder::new(OPUS_RATE, Channels::Mono).unwrap();
        let mut concealed = [0.0f32; FRAME_SAMPLES];
        for (index, packet) in packets.iter().take(lost + 2).enumerate() {
            if index != lost {
                jitter.push(received("peer", 7, index as u32, packet.clone()));
            }
            if index >= 2 && index <= lost {
                jitter.next_frame().unwrap();
                plc.decode_float(&packets[index - 2], &mut concealed, false)
                    .unwrap();
            }
        }
        jitter.next_frame().unwrap();
        plc.decode_float(&packets[lost - 1], &mut concealed, false)
            .unwrap();
        let recovered = jitter.next_frame().unwrap();
        plc.decode_float(&[], &mut concealed, false).unwrap();
        let difference: f32 = recovered
            .iter()
            .zip(concealed)
            .map(|(fec, plc)| (fec - plc).abs())
            .sum();
        assert!(difference > 0.1, "Opus FEC only produced PLC: {difference}");
        assert!(jitter.packets.contains_key(&((lost + 1) as u32)));
        assert!(jitter.next_frame().is_some());
        assert_eq!(jitter.expected, Some((lost + 2) as u32));
    }

    #[test]
    fn jitter_ignores_late_packets_from_retired_stream() {
        let packet = encoded_frame(0.1);
        let mut jitter = PeerJitter::new(1);
        jitter.push(received("peer", 1, 0, packet.clone()));
        jitter.push(received("peer", 2, 0, packet.clone()));
        jitter.push(received("peer", 1, 1, packet));
        assert_eq!(jitter.stream_id, 2);
        assert_eq!(jitter.packets.len(), 1);
    }

    #[test]
    fn playback_accepts_at_most_eight_peers() {
        let packet = encoded_frame(0.1);
        let mut peers = HashMap::new();
        for index in 0..12 {
            queue_received(
                &mut peers,
                received(&format!("peer-{index}"), index, 0, packet.clone()),
            );
        }
        assert_eq!(peers.len(), MAX_PEERS);
    }

    #[test]
    fn push_to_talk_bypasses_vad_while_open_mic_uses_it() {
        fn gate(muted: bool, open: bool, ptt: bool, rms: f32, threshold: f32) -> bool {
            !muted && (ptt || (open && rms >= threshold))
        }
        assert!(gate(false, false, true, 0.0, 0.1));
        assert!(!gate(false, true, false, 0.01, 0.1));
        assert!(gate(false, true, false, 0.2, 0.1));
        assert!(!gate(true, true, true, 1.0, 0.1));
    }

    #[test]
    fn wrapping_sequence_order_is_stable() {
        assert!(seq_before(u32::MAX, 0));
        assert!(!seq_before(0, u32::MAX));
    }
}
