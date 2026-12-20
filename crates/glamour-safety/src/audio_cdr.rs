//! Memory-safe Rust audio verification and Content Disarm & Reconstruction (CDR).
//!
//! Decodes untrusted MP3 bitstreams completely in pure Rust (`symphonia`) before any
//! audio bytes reach Deadlock's C++ `soundsystem.dll`, measuring true decoded RMS dBFS
//! loudness and duration (closing MP3 ear-rape and header-spoofing bypasses) and
//! reconstructing clean canonical `PCM16` `.vsnd_c` payloads whenever they fit the slot.

use std::io::Cursor;

use crate::validator::kv3_as_i64;

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_MP3, Decoder, DecoderOptions};
use symphonia::core::errors::Error as SymphError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::default::codecs::MpaDecoder;
use symphonia::default::formats::MpaReader;
use glamour_vrf::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
use glamour_vrf::vrf::VrfResource;

#[derive(Debug, Clone)]
pub struct DecodedAudioStats {
    pub sample_rate: u32,
    pub channels: u32,
    pub duration_secs: f64,
    pub rms_dbfs: f64,
    pub pcm16_le: Vec<u8>,
}

/// Maximum leading ID3v2 metadata bytes tolerated before raw MP3 frames.
/// FFmpeg writes a ~45-byte `ID3v2.4` `TSSE=Lavf...` header by default when compiling MP3 mods;
/// capping at 64 KiB accepts standard encoder tags while blocking embedded payload/cover-art bombs.
const MAX_ID3V2_METADATA_BYTES: usize = 64 * 1024;

/// Strips up to two valid leading ID3v2 headers (`ID3v2.2`/`2.3`/`2.4`) from an MP3 stream,
/// enforcing strict synchsafe size decoding and the `MAX_ID3V2_METADATA_BYTES` cap.
pub fn strip_leading_id3v2(mut bytes: &[u8]) -> Result<&[u8], String> {
    let mut total_stripped = 0usize;
    for _ in 0..2 {
        if !bytes.starts_with(b"ID3") {
            break;
        }
        if bytes.len() < 10 {
            return Err("truncated ID3v2 header in MP3 stream".into());
        }
        let major = bytes[3];
        let minor = bytes[4];
        let flags = bytes[5];
        let s0 = bytes[6];
        let s1 = bytes[7];
        let s2 = bytes[8];
        let s3 = bytes[9];
        if major == 0xFF
            || minor == 0xFF
            || (s0 | s1 | s2 | s3) & 0x80 != 0
        {
            return Err("malformed ID3v2 header in MP3 stream".into());
        }
        let body_len = ((s0 as usize) << 21)
            | ((s1 as usize) << 14)
            | ((s2 as usize) << 7)
            | (s3 as usize);
        let footer_len = if (flags & 0x10) != 0 { 10usize } else { 0usize };
        let tag_len = 10usize
            .saturating_add(body_len)
            .saturating_add(footer_len);
        total_stripped = total_stripped.saturating_add(tag_len);
        if total_stripped > MAX_ID3V2_METADATA_BYTES {
            return Err(format!(
                "ID3v2 tag ({total_stripped} B) exceeds {MAX_ID3V2_METADATA_BYTES} B safety cap"
            ));
        }
        if tag_len > bytes.len() {
            return Err("ID3v2 tag extends past end of MP3 stream".into());
        }
        bytes = &bytes[tag_len..];
    }
    Ok(bytes)
}

/// Computes peak RMS dBFS across sliding 200ms windows (100ms hop) over interleaved PCM16 LE bytes.
/// Catches silence-padded ear-rape bursts that dilute whole-clip RMS below the loudness floor.
pub fn pcm16_windowed_peak_rms_dbfs(pcm16_le: &[u8], sample_rate: u32, channels: u32) -> f64 {
    let total_samples = pcm16_le.len() / 2;
    if total_samples == 0 {
        return -120.0;
    }
    let ch = channels.max(1) as usize;
    let rate = sample_rate.max(8000) as usize;
    let win_samples = (rate / 5).saturating_mul(ch).max(ch); // 200ms window
    let step_samples = (win_samples / 2).max(ch); // 100ms hop (50% overlap)

    let (chunks, _) = pcm16_le.as_chunks::<2>();
    if chunks.len() <= win_samples {
        let mut sum_sq = 0.0f64;
        for c in chunks {
            let s = i16::from_le_bytes(*c) as f64 / 32768.0;
            sum_sq += s * s;
        }
        let rms = (sum_sq / (chunks.len() as f64)).sqrt();
        return if rms <= 1e-12 {
            -120.0
        } else {
            20.0 * rms.log10()
        };
    }

    let mut max_rms = 0.0f64;
    let mut pos = 0usize;
    while pos < chunks.len() {
        let end = (pos + win_samples).min(chunks.len());
        let len = end - pos;
        if len < win_samples / 4 && pos > 0 {
            break;
        }
        let mut sum_sq = 0.0f64;
        for c in &chunks[pos..end] {
            let s = i16::from_le_bytes(*c) as f64 / 32768.0;
            sum_sq += s * s;
        }
        let rms = (sum_sq / (len as f64)).sqrt();
        if rms > max_rms {
            max_rms = rms;
        }
        if end == chunks.len() {
            break;
        }
        pos += step_samples;
    }
    if max_rms <= 1e-12 {
        -120.0
    } else {
        20.0 * max_rms.log10()
    }
}

/// Target maximum 200ms windowed RMS ceiling in dBFS for untrusted peer audio.
pub const TARGET_WINDOWED_RMS_DBFS: f64 = -12.0;
/// True-peak ceiling in dBFS (~27570 on signed 16-bit PCM) so instantaneous spikes cannot clip at 0 dBFS.
pub const PEAK_CEILING_DBFS: f64 = -1.5;
/// Soft-knee onset in dBFS for C2-smooth `tanh` peak limiting below `PEAK_CEILING_DBFS`.
const PEAK_SOFT_KNEE_DBFS: f64 = -3.0;

/// Deterministically attenuates and peak-limits interleaved little-endian `PCM16` samples in place
/// so untrusted peer audio cannot exceed `-12.0 dBFS` 200ms windowed RMS or `-1.5 dBFS` peak.
///
/// - Never boosts quiet audio (applied gain is strictly `<= 1.0`).
/// - Leaves audio whose 200ms windowed peak RMS is `<= -12.0 dBFS` and peak magnitude is
///   `<= -1.5 dBFS` completely untouched (bit-identical) and returns `false`.
/// - Returns `true` when RMS gain reduction and/or soft-knee peak limiting was applied.
pub fn normalize_and_limit_pcm16(pcm16_le: &mut [u8], sample_rate: u32, channels: u32) -> bool {
    if pcm16_le.len() < 2 {
        return false;
    }

    let peak_rms_db = pcm16_windowed_peak_rms_dbfs(pcm16_le, sample_rate, channels);
    let needs_rms_attenuation =
        peak_rms_db.is_finite() && peak_rms_db > TARGET_WINDOWED_RMS_DBFS;
    let rms_gain = if needs_rms_attenuation {
        10f64
            .powf((TARGET_WINDOWED_RMS_DBFS - peak_rms_db) / 20.0)
            .clamp(0.0, 1.0)
    } else {
        1.0
    };

    let peak_ceiling = 10f64.powf(PEAK_CEILING_DBFS / 20.0);
    let peak_ceiling_i16 = (peak_ceiling * 32768.0).floor() as i32;
    let peak_knee = 10f64.powf(PEAK_SOFT_KNEE_DBFS / 20.0);
    let knee_headroom = peak_ceiling - peak_knee;

    let (chunks, _) = pcm16_le.as_chunks_mut::<2>();
    let mut max_abs_sample: i32 = 0;
    for chunk in chunks.iter() {
        let abs = i32::from(i16::from_le_bytes(*chunk)).abs();
        if abs > max_abs_sample {
            max_abs_sample = abs;
        }
    }

    let max_post_rms_norm = (f64::from(max_abs_sample) / 32768.0) * rms_gain;
    let needs_peak_limit = if needs_rms_attenuation {
        max_post_rms_norm > peak_ceiling
    } else {
        max_abs_sample > peak_ceiling_i16
    };

    if !needs_rms_attenuation && !needs_peak_limit {
        return false;
    }

    let clamp_bound = f64::from(peak_ceiling_i16);
    for chunk in chunks {
        let mut norm = (f64::from(i16::from_le_bytes(*chunk)) / 32768.0) * rms_gain;
        if needs_peak_limit {
            let abs = norm.abs();
            if abs > peak_knee {
                let excess = abs - peak_knee;
                let shaped = peak_knee + knee_headroom * (excess / knee_headroom).tanh();
                norm = shaped.copysign(norm);
            }
        }
        // Truncate toward zero so quantization never pushes windowed RMS or peaks back above target.
        let out = (norm * 32768.0)
            .trunc()
            .clamp(-clamp_bound, clamp_bound) as i16;
        *chunk = out.to_le_bytes();
    }

    true
}

/// Computes the exact byte length of consecutive valid MPEG Layer I/II/III frames from the start
/// of `raw_mp3`, trimming trailing ID3v1 (`TAG...`), APEv2 (`APETAGEX...`), and appended garbage.
pub fn trim_trailing_mp3_junk(raw_mp3: &[u8]) -> &[u8] {
    let mut pos = 0usize;
    let mut last_valid_end = 0usize;
    while pos + 4 <= raw_mp3.len() {
        let Some(frame_len) = mpeg_frame_length(&raw_mp3[pos..]) else {
            break;
        };
        let Some(next) = pos.checked_add(frame_len) else {
            break;
        };
        if next > raw_mp3.len() {
            break;
        }
        last_valid_end = next;
        pos = next;
    }
    if last_valid_end > 0 {
        return &raw_mp3[..last_valid_end];
    }
    // Fallback: strip standard trailing ID3v1 (128 bytes starting with "TAG") if present.
    let mut slice = raw_mp3;
    if slice.len() > 128 && &slice[slice.len() - 128..slice.len() - 125] == b"TAG" {
        slice = &slice[..slice.len() - 128];
    }
    // Strip trailing APEv2 footer ("APETAGEX" 32-byte footer) if present.
    if slice.len() > 32 && &slice[slice.len() - 32..slice.len() - 24] == b"APETAGEX" {
        let tag_size = u32::from_le_bytes(
            slice[slice.len() - 20..slice.len() - 16]
                .try_into()
                .unwrap(),
        ) as usize;
        let flags = u32::from_le_bytes(
            slice[slice.len() - 12..slice.len() - 8]
                .try_into()
                .unwrap(),
        );
        let has_header = (flags & (1 << 31)) != 0;
        let total = tag_size.saturating_add(if has_header { 32 } else { 0 });
        if total > 0 && total < slice.len() {
            slice = &slice[..slice.len() - total];
        }
    }
    slice
}

fn mpeg_frame_length(hdr: &[u8]) -> Option<usize> {
    if hdr.len() < 4 || hdr[0] != 0xFF || (hdr[1] & 0xE0) != 0xE0 {
        return None;
    }
    let version_bits = (hdr[1] >> 3) & 0x03; // 0=2.5, 1=reserved, 2=2, 3=1
    let layer_bits = (hdr[1] >> 1) & 0x03; // 1=Layer III, 2=Layer II, 3=Layer I
    if version_bits == 1 || layer_bits == 0 {
        return None;
    }
    let bitrate_idx = ((hdr[2] >> 4) & 0x0F) as usize;
    let srate_idx = ((hdr[2] >> 2) & 0x03) as usize;
    let padding = ((hdr[2] >> 1) & 0x01) as usize;
    if bitrate_idx == 0 || bitrate_idx == 15 || srate_idx == 3 {
        return None;
    }

    let sample_rate: usize = match (version_bits, srate_idx) {
        (3, 0) => 44100,
        (3, 1) => 48000,
        (3, 2) => 32000,
        (2, 0) => 22050,
        (2, 1) => 24000,
        (2, 2) => 16000,
        (0, 0) => 11025,
        (0, 1) => 12000,
        (0, 2) => 8000,
        _ => return None,
    };

    let kbps: usize = match (version_bits == 3, layer_bits) {
        (true, 3) => [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448][bitrate_idx],
        (true, 2) => [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384][bitrate_idx],
        (true, 1) => [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320][bitrate_idx],
        (false, 3) => [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256][bitrate_idx],
        (false, 1 | 2) => [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160][bitrate_idx],
        _ => return None,
    };
    if kbps == 0 {
        return None;
    }

    let len = if layer_bits == 3 {
        // Layer I
        ((12 * kbps * 1000) / sample_rate + padding) * 4
    } else if layer_bits == 1 && version_bits != 3 {
        // MPEG-2 / 2.5 Layer III (576 samples/frame -> 72 bytes per kbps)
        (72 * kbps * 1000) / sample_rate + padding
    } else {
        // MPEG-1 Layer II/III or MPEG-2 Layer II (1152 samples/frame -> 144 bytes per kbps)
        (144 * kbps * 1000) / sample_rate + padding
    };
    (len >= 4).then_some(len)
}

fn kv3_usize(n: &Kv3Node) -> Option<usize> {
        match n.value {
            Kv3Value::UInt8(v) => Some(v as usize),
            Kv3Value::Int8(v) if v >= 0 => Some(v as usize),
            Kv3Value::UInt16(v) => Some(v as usize),
            Kv3Value::Int16(v) if v >= 0 => Some(v as usize),
            Kv3Value::UInt32(v) => usize::try_from(v).ok(),
            Kv3Value::Int32(v) if v >= 0 => usize::try_from(v).ok(),
            Kv3Value::UInt64(v) => usize::try_from(v).ok(),
            Kv3Value::Int64(v) if v >= 0 => usize::try_from(v).ok(),
            _ => None,
        }
}

/// Validate every frame, including those a decoder may skip during resynchronization.
fn mp3_samples(stream: &[u8], rate: usize, channels: usize) -> Result<usize, String> {
    count_mp3_samples(stream, rate, channels, 20_000)
}

fn count_mp3_samples(
    mut stream: &[u8],
    rate: usize,
    channels: usize,
    frame_limit: usize,
) -> Result<usize, String> {
    let mut samples = 0;
    let mut frames = 0;
    while !stream.is_empty() {
        frames += 1;
        if frames > frame_limit {
            return Err("MP3 frame count exceeds safety cap".into());
        }
        let length = mpeg_frame_length(stream).ok_or("invalid MP3 frame header")?;
        let version = (stream[1] >> 3) & 3;
        let index = ((stream[2] >> 2) & 3) as usize;
        let actual_rate = [44100usize, 48000, 32000][index] >> (3 - version).min(2);
        let actual_channels = if stream[3] >> 6 == 3 { 1 } else { 2 };
        if (stream[1] >> 1) & 3 != 1 || rate != actual_rate || channels != actual_channels {
            return Err(format!("MP3 frame at sample {samples} has {actual_rate} Hz, {actual_channels} channels"));
        }
        stream = stream.get(length..).ok_or("truncated MP3 frame")?;
        samples += if version == 3 { 1152 } else { 576 };
    }
    Ok(samples)
}

// Stock reaches 28,276 frames. Header scans allocate no PCM, unlike decoding.
const MAX_STREAM_FRAMES: usize = 32_768;

fn has_no_streams(node: &Kv3Node) -> bool {
    match &node.value {
        Kv3Value::Object(fields) => fields.iter().all(|(key, value)| {
            if key == "m_nStreamingSize" {
                kv3_usize(value) == Some(0)
            } else {
                has_no_streams(value)
            }
        }),
        Kv3Value::Array(items) => items.iter().all(has_no_streams),
        _ => true,
    }
}

pub fn check_vsnd_stream(raw: &[u8]) -> Result<(), String> {
    let resource = VrfResource::parse(raw).map_err(|e| e.to_string())?;
    let mut controls = resource.blocks.iter().filter(|b| &b.tag == b"CTRL");
    let ctrl = controls.next().ok_or("missing CTRL")?;
    let doc = Kv3Document::parse(&ctrl.data).map_err(|e| e.to_string())?;
    if controls.next().is_some() || doc.has_duplicate_keys() {
        return Err("ambiguous or unsupported sound container".into());
    }
    let sound = doc.root.get("m_vSound").ok_or("missing m_vSound")?;
    match doc.root.get("_class").and_then(Kv3Node::as_str) {
        Some("CVoiceContainerDefault") => check_sound_fields(sound, &resource.trailing_data),
        // Stock composites reference other sounds and have no stream of their own.
        Some("CVoiceContainerParameterBlender" | "CVoiceContainerLoopTrigger"
            | "CVoiceContainerLoopTriggerWithRandomPanner")
            if resource.trailing_data.is_empty()
                && has_no_streams(&doc.root)
                && ["m_nRate", "m_nChannels", "m_nSampleCount", "m_nStreamingSize"]
                    .iter().all(|key| sound.get(key).and_then(kv3_usize) == Some(0)) => Ok(()),
        _ => Err("unsupported sound container or unexpected composite stream".into()),
    }
}

pub(crate) fn check_sound_fields(sound: &Kv3Node, stream: &[u8]) -> Result<(), String> {
    check_stream_fields(sound, stream)?;
    check_timing(sound)
}

fn check_stream_fields(sound: &Kv3Node, stream: &[u8]) -> Result<(), String> {
    let number = |key| sound.get(key).and_then(kv3_usize).ok_or_else(|| format!("missing {key}"));
    let rate = number("m_nRate")?;
    let channels = number("m_nChannels")?;
    let count = number("m_nSampleCount")?;
    let size = number("m_nStreamingSize")?;
    if !(8000..=96000).contains(&rate) || !(1..=2).contains(&channels) || count == 0
        || size == 0 || size > stream.len()
    {
        return Err("invalid rate, channels, sample count or stream length".into());
    }
    // Bytes past the declared stream are never played and are dropped on rebuild.
    let stream = &stream[..size];
    match sound.get("m_nFormat").and_then(Kv3Node::as_str) {
        Some("PCM16") => {
            if count.checked_mul(channels * 2) != Some(size)
                || sound.get("m_nBits").is_some_and(|n| kv3_usize(n) != Some(16))
            {
                return Err("PCM16 sample count mismatch".into());
            }
        }
        Some("MP3") => {
            let samples = count_mp3_samples(stream, rate, channels, MAX_STREAM_FRAMES)?;
            // Stock omits up to 3,455 samples of encoder delay and padding.
            if count > samples {
                return Err(format!("MP3 sample count {count} differs from {samples}"));
            }
        }
        _ => return Err("unsupported sound format".into()),
    }
    Ok(())
}

/// Strictly decodes an untrusted raw MP3 stream in pure Rust (`verify = true`),
/// enforcing a hard decoded-sample cap so compressed silence bombs cannot OOM.
pub fn decode_and_verify_mp3(
    mp3_bytes: &[u8],
    max_duration_secs: f64,
) -> Result<DecodedAudioStats, String> {
    if !max_duration_secs.is_finite() || max_duration_secs <= 0.0 {
        return Err("invalid non-finite or non-positive max_duration_secs".into());
    }
    let raw_mp3 = strip_leading_id3v2(mp3_bytes)?;
    if raw_mp3.len() < 4 || raw_mp3[0] != 0xFF || (raw_mp3[1] & 0xE0) != 0xE0 {
        return Err("MP3 missing raw frame sync header (0xFF 0xE0)".into());
    }

    let cursor = Cursor::new(raw_mp3.to_vec());
    let mss = MediaSourceStream::new(Box::new(cursor), Default::default());
    let mut reader = MpaReader::try_new(
        mss,
        &FormatOptions {
            enable_gapless: false,
            ..Default::default()
        },
    )
    .map_err(|e| format!("invalid MP3 container: {e}"))?;

    let track = reader
        .default_track()
        .ok_or_else(|| "MP3 contains no audio track".to_string())?;
    if track.codec_params.codec != CODEC_TYPE_MP3 {
        return Err("MP3 track codec mismatch".into());
    }
    let codec_params = track.codec_params.clone();
    let track_id = track.id;

    let mut decoder = MpaDecoder::try_new(&codec_params, &DecoderOptions { verify: true })
        .map_err(|e| format!("MP3 decoder init failed: {e}"))?;

    let mut sample_rate = codec_params.sample_rate.unwrap_or(0);
    let mut channels = codec_params.channels.map(|c| c.count() as u32).unwrap_or(0);
    let mut pcm_samples: Vec<i16> = Vec::new();
    let mut sum_sq = 0.0f64;
    let mut packets_decoded = 0usize;

    // Hard sample budget (~2.8M samples = 15s @ 96 kHz stereo) caps memory even on silence bombs.
    let hard_max_samples = ((max_duration_secs + 0.5) * 96_000.0 * 2.0) as usize;

    loop {
        let packet = match reader.next_packet() {
            Ok(p) => p,
            Err(SymphError::IoError(ref ioe))
                if ioe.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphError::ResetRequired) => {
                return Err("MP3 stream reset mid-clip disallowed".into());
            }
            Err(e) => return Err(format!("corrupt MP3 packet: {e}")),
        };

        if packet.track_id() != track_id {
            continue;
        }
        packets_decoded += 1;
        if packets_decoded > 20_000 {
            return Err("MP3 frame count exceeds safety cap".into());
        }

        let decoded = decoder
            .decode(&packet)
            .map_err(|e| format!("corrupt MP3 frame: {e}"))?;
        let spec = *decoded.spec();
        if sample_rate == 0 {
            sample_rate = spec.rate;
            channels = spec.channels.count() as u32;
        } else if spec.rate != sample_rate || spec.channels.count() as u32 != channels {
            return Err("MP3 changed sample rate or channel count mid-stream".into());
        }
        if !(8000..=96000).contains(&sample_rate) || !(1..=2).contains(&channels) {
            return Err(format!(
                "MP3 unsupported rate={sample_rate} ch={channels}"
            ));
        }

        let mut sbuf = SampleBuffer::<i16>::new(decoded.capacity() as u64, spec);
        sbuf.copy_interleaved_ref(decoded);
        let samples = sbuf.samples();

        let rate_max_samples = ((max_duration_secs + 0.5) * (sample_rate as f64) * (channels as f64))
            .ceil() as usize;
        if pcm_samples.len().saturating_add(samples.len()) > rate_max_samples.min(hard_max_samples)
        {
            return Err(format!(
                "decoded MP3 duration exceeds {max_duration_secs:.2}s cap"
            ));
        }

        for &s in samples {
            let norm = (s as f64) / 32768.0;
            sum_sq += norm * norm;
            pcm_samples.push(s);
        }
    }

    if pcm_samples.is_empty() || sample_rate == 0 || channels == 0 {
        return Err("MP3 decoded to zero audio samples".into());
    }

    let frames = pcm_samples.len() / (channels as usize);
    let duration_secs = (frames as f64) / (sample_rate as f64);
    let rms = (sum_sq / (pcm_samples.len() as f64)).sqrt();
    let rms_dbfs = if rms <= 1e-12 {
        -120.0
    } else {
        20.0 * rms.log10()
    };

    let mut pcm16_le = Vec::with_capacity(pcm_samples.len() * 2);
    for s in pcm_samples {
        pcm16_le.extend_from_slice(&s.to_le_bytes());
    }

    Ok(DecodedAudioStats {
        sample_rate,
        channels,
        duration_secs,
        rms_dbfs,
        pcm16_le,
    })
}

fn check_timing(sound: &Kv3Node) -> Result<(), String> {
    let rate = sound.get("m_nRate").and_then(kv3_usize).ok_or("missing rate")?;
    let count = sound.get("m_nSampleCount").and_then(kv3_usize).ok_or("missing sample count")?;
    let duration = match sound.get("m_flDuration").map(|n| &n.value) {
        Some(Kv3Value::Float(v)) => f64::from(*v),
        Some(Kv3Value::Double(v)) => *v,
        _ => return Err("missing or invalid sound duration".into()),
    };
    // Source stores duration as a float even when the KV3 node is a double.
    let tolerance = 1.0 + count as f64 * f64::from(f32::EPSILON);
    if count == 0 || rate == 0 || !duration.is_finite() || duration <= 0.0
        || (duration * rate as f64 - count as f64).abs() > tolerance
    {
        return Err("duration disagrees with sample count and rate".into());
    }
    let position = |key, default| sound.get(key).map_or(Ok(default), |node| {
        kv3_as_i64(node).ok_or_else(|| format!("invalid {key}"))
    });
    let start = position("m_nLoopStart", -1)?;
    let end = position("m_nLoopEnd", 0)?;
    // Stock Pocket pulse delay ends its loop at 150,816 for 135,835 samples.
    // Peer rebuilds reset out-of-range ends in fix_loop_points.
    if start < -1 || start >= count as i64 || end < 0 || end > i64::from(i32::MAX)
        || (end != 0 && end <= start)
    {
        return Err("invalid sound loop range".into());
    }
    Ok(())
}

fn fix_loop_points(sound: &mut Kv3Node, count: u32, divisor: u32) -> Result<(), String> {
    let mut start = -1;
    for key in ["m_nLoopStart", "m_nLoopEnd"] {
        let Some(value) = sound.get(key) else { continue };
        let original = kv3_as_i64(value);
        let scaled = original.unwrap_or(-1).div_euclid(i64::from(divisor));
        // Loop end is inclusive. Zero means no explicit end.
        let fixed = if key == "m_nLoopStart" {
            start = if scaled >= i64::from(count) { 0 } else { scaled.max(-1) };
            start
        } else if scaled <= start || scaled < 0 || scaled >= i64::from(count) {
            0
        } else {
            scaled
        };
        if original != Some(fixed) {
            let value = Kv3Value::Int32(i32::try_from(fixed).map_err(|_| "loop point overflow")?);
            sound.set_field(key, Kv3Node { flag: 0, value }).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Content Disarm & Reconstruction (CDR) for untrusted peer `.vsnd_c` audio:
/// - Strips unexpected VRF blocks (keeping only `CTRL`, `DATA`, `RED2`, `RERL`).
/// - Trims trailing garbage past `m_nStreamingSize` on `PCM16` inputs and applies peak +
///   200ms windowed-RMS loudness limiting (`-12.0 dBFS` RMS / `-1.5 dBFS` peak ceiling).
/// - Re-encodes decoded `MP3` bitstreams into clean canonical, loudness-limited `PCM16` whenever the
///   final serialized `.vsnd_c` fits within `max_slot_bytes` (downmixing stereo -> mono if needed),
///   preventing untrusted MP3 bitstreams from ever reaching Deadlock's C++ MP3 decoder.
/// - On MP3 fallback (when PCM16 exceeds `max_slot_bytes`), strips ID3v2 headers and trailing
///   ID3v1/APEv2/junk after MP3 frames, and fails closed if CTRL KV3 serialization fails.
pub fn disarm_vsnd_bytes(
    raw_vsnd: &[u8],
    max_slot_bytes: usize,
    max_duration_secs: f64,
) -> Result<Vec<u8>, String> {
    if !max_duration_secs.is_finite() || max_duration_secs <= 0.0 {
        return Err("invalid non-finite or non-positive max_duration_secs".into());
    }
    let mut vrf = VrfResource::parse(raw_vsnd).map_err(|e| e.to_string())?;
    vrf.blocks
        .retain(|b| matches!(&b.tag, b"CTRL" | b"DATA" | b"RED2" | b"RERL"));

    // Reject duplicate singleton blocks so a second CTRL/DATA/RED2/RERL cannot bypass CDR.
    let mut seen_tags = std::collections::HashSet::new();
    for blk in &vrf.blocks {
        if !seen_tags.insert(blk.tag) {
            return Err(format!(
                "vsnd_c contains duplicate '{}' block",
                String::from_utf8_lossy(&blk.tag)
            ));
        }
    }

    let ctrl_idx = vrf
        .blocks
        .iter()
        .position(|b| &b.tag == b"CTRL")
        .ok_or_else(|| "vsnd_c missing CTRL block".to_string())?;

    let mut doc = Kv3Document::parse(&vrf.blocks[ctrl_idx].data).map_err(|e| e.to_string())?;
    if doc.has_duplicate_keys() {
        return Err("vsnd_c CTRL KV3 contains duplicate object keys".into());
    }
    let class_name = doc
        .root
        .get("_class")
        .and_then(Kv3Node::as_str)
        .unwrap_or("");
    if class_name != "CVoiceContainerDefault" {
        return Err(format!(
            "unsupported vsnd_c container '{class_name}' (expected CVoiceContainerDefault)"
        ));
    }
    let fmt = doc
        .root
        .get("m_vSound")
        .and_then(|v| v.get("m_nFormat"))
        .and_then(Kv3Node::as_str)
        .unwrap_or("")
        .to_string();
    let declared_streaming_size = doc
        .root
        .get("m_vSound")
        .and_then(|vs| vs.get("m_nStreamingSize"))
        .and_then(kv3_usize)
        .unwrap_or(0);

    if fmt == "PCM16" {
        let channels = doc
            .root
            .get("m_vSound")
            .and_then(|vs| vs.get("m_nChannels"))
            .and_then(kv3_usize)
            .unwrap_or(0);
        if channels == 0 || channels > 2 {
            return Err(format!("PCM16 m_nChannels ({channels}) invalid"));
        }
        let sample_rate = doc
            .root
            .get("m_vSound")
            .and_then(|vs| vs.get("m_nRate"))
            .and_then(kv3_usize)
            .and_then(|r| u32::try_from(r).ok())
            .unwrap_or(0);
        if !(8000..=96000).contains(&sample_rate) {
            return Err(format!("PCM16 m_nRate ({sample_rate}) invalid"));
        }
        if let Some(bits_node) = doc.root.get("m_vSound").and_then(|vs| vs.get("m_nBits"))
            && kv3_usize(bits_node) != Some(16)
        {
            return Err("PCM16 m_nBits must be 16".into());
        }
        let frame_align = 2 * channels;
        if declared_streaming_size == 0
            || declared_streaming_size > vrf.trailing_data.len()
            || !declared_streaming_size.is_multiple_of(frame_align)
        {
            return Err(format!(
                "PCM16 m_nStreamingSize ({declared_streaming_size}) invalid for payload ({} B, align {frame_align})",
                vrf.trailing_data.len()
            ));
        }
        let actual_frames = declared_streaming_size / frame_align;
        let real_dur = (actual_frames as f64) / (sample_rate as f64);
        if !real_dur.is_finite() || real_dur <= 0.0 || real_dur > max_duration_secs {
            return Err(format!(
                "PCM16 duration {real_dur:.2}s exceeds {max_duration_secs:.2}s ceiling"
            ));
        }
        if let Some(sc_node) = doc.root.get("m_vSound").and_then(|vs| vs.get("m_nSampleCount")) {
            let Some(sc) = kv3_usize(sc_node) else {
                return Err("PCM16 m_nSampleCount has invalid type".into());
            };
            if sc > actual_frames {
                return Err(format!(
                    "PCM16 m_nSampleCount ({sc}) exceeds actual payload frames ({actual_frames})"
                ));
            }
        }
        let sample_count_u32 = u32::try_from(actual_frames)
            .map_err(|_| "PCM16 sample_count exceeds u32".to_string())?;
        let streaming_u32 = u32::try_from(declared_streaming_size)
            .map_err(|_| "PCM16 payload exceeds u32".to_string())?;
        if let Some(vs) = doc.root.get_mut("m_vSound") {
            vs.set_field(
                "m_nSampleCount",
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(sample_count_u32),
                },
            )
            .map_err(|e| e.to_string())?;
            vs.set_field(
                "m_nStreamingSize",
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(streaming_u32),
                },
            )
            .map_err(|e| e.to_string())?;
            vs.set_field(
                "m_flDuration",
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::Float(real_dur as f32),
                },
            )
            .map_err(|e| e.to_string())?;
            fix_loop_points(vs, sample_count_u32, 1)?;
        }
        let rebuilt_ctrl = doc
            .serialize(true)
            .map_err(|e| format!("failed to serialize disarmed PCM16 CTRL KV3: {e}"))?;
        vrf.blocks[ctrl_idx].data = rebuilt_ctrl;
        vrf.trailing_data.truncate(declared_streaming_size);
        normalize_and_limit_pcm16(
            &mut vrf.trailing_data[..declared_streaming_size],
            sample_rate,
            channels as u32,
        );
        let out = vrf.serialize().map_err(|e| e.to_string())?;
        if out.len() > max_slot_bytes {
            return Err(format!(
                "disarmed PCM16 vsnd_c ({} B) exceeds slot capacity ({max_slot_bytes} B)",
                out.len()
            ));
        }
        return Ok(out);
    }

    if fmt == "MP3" {
        if declared_streaming_size == 0 || declared_streaming_size > vrf.trailing_data.len() {
            return Err(format!(
                "MP3 m_nStreamingSize ({declared_streaming_size}) invalid for payload ({} B)",
                vrf.trailing_data.len()
            ));
        }
        let effective_tail = &vrf.trailing_data[..declared_streaming_size];
        let stripped_head = strip_leading_id3v2(effective_tail)?;
        let candidate_clean = trim_trailing_mp3_junk(stripped_head);
        if stripped_head.get(candidate_clean.len()) == Some(&0xff) {
            return Err("truncated MP3 frame".into());
        }
        let decoded = decode_and_verify_mp3(candidate_clean, max_duration_secs)?;
        if decoded.duration_secs > max_duration_secs {
            return Err("decoded MP3 exceeds duration limit".into());
        }
        mp3_samples(candidate_clean, decoded.sample_rate as usize, decoded.channels as usize)?;

        let try_build_pcm = |mut pcm_bytes: Vec<u8>, ch: u32, rate: u32| -> Result<Vec<u8>, String> {
            normalize_and_limit_pcm16(&mut pcm_bytes, rate, ch);
            let mut candidate_doc = doc.clone();
            let sample_count = u32::try_from(pcm_bytes.len() / (2 * ch as usize))
                .map_err(|_| "PCM16 sample_count exceeds u32".to_string())?;
            let streaming_u32 = u32::try_from(pcm_bytes.len())
                .map_err(|_| "PCM16 payload exceeds u32".to_string())?;
            if let Some(vs) = candidate_doc.root.get_mut("m_vSound") {
                vs.set_field("m_nFormat", Kv3Node::string("PCM16"))
                    .map_err(|e| e.to_string())?;
                vs.set_field(
                    "m_nBits",
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(16),
                    },
                )
                .map_err(|e| e.to_string())?;
                vs.set_field(
                    "m_nChannels",
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(ch),
                    },
                )
                .map_err(|e| e.to_string())?;
                vs.set_field(
                    "m_nRate",
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(rate),
                    },
                )
                .map_err(|e| e.to_string())?;
                vs.set_field(
                    "m_nSampleCount",
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(sample_count),
                    },
                )
                .map_err(|e| e.to_string())?;
                vs.set_field(
                    "m_nStreamingSize",
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(streaming_u32),
                    },
                )
                .map_err(|e| e.to_string())?;
                vs.set_field(
                    "m_flDuration",
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::Float(sample_count as f32 / rate as f32),
                    },
                )
                .map_err(|e| e.to_string())?;
                fix_loop_points(vs, sample_count, decoded.sample_rate / rate)?;
            }
            let rebuilt_ctrl = candidate_doc
                .serialize(true)
                .map_err(|e| format!("failed to serialize disarmed PCM16 CTRL KV3: {e}"))?;
            let mut candidate_vrf = vrf.clone();
            candidate_vrf.blocks[ctrl_idx].data = rebuilt_ctrl;
            candidate_vrf.trailing_data = pcm_bytes;
            candidate_vrf.serialize().map_err(|e| e.to_string())
        };

        // 1. Try native channels PCM16 if raw payload can plausibly fit within `max_slot_bytes`.
        if decoded.pcm16_le.len() < max_slot_bytes {
            let serialized = try_build_pcm(decoded.pcm16_le.clone(), decoded.channels, decoded.sample_rate)?;
            if serialized.len() <= max_slot_bytes {
                return Ok(serialized);
            }
        }

        let mut mono = if decoded.channels == 2 {
            let mut mono = Vec::with_capacity(decoded.pcm16_le.len() / 2);
            for frame in decoded.pcm16_le.as_chunks::<4>().0 {
                let l = i16::from_le_bytes([frame[0], frame[1]]) as i32;
                let r = i16::from_le_bytes([frame[2], frame[3]]) as i32;
                mono.extend_from_slice(&(((l + r) / 2) as i16).to_le_bytes());
            }
            mono
        } else {
            decoded.pcm16_le.clone()
        };
        let mut rate = decoded.sample_rate;
        loop {
            if mono.len() < max_slot_bytes {
                let serialized = try_build_pcm(mono.clone(), 1, rate)?;
                if serialized.len() <= max_slot_bytes {
                    return Ok(serialized);
                }
            }
            if rate < 16000 || rate % 2 != 0 {
                break;
            }
            // Low-pass adjacent samples before reducing the rate by two.
            let frames = mono.len() / 4;
            for i in 0..frames {
                let a = i16::from_le_bytes([mono[4*i], mono[4*i+1]]) as i32;
                let b = i16::from_le_bytes([mono[4*i+2], mono[4*i+3]]) as i32;
                mono[2*i..2*i+2].copy_from_slice(&(((a+b)/2) as i16).to_le_bytes());
            }
            mono.truncate(frames * 2);
            rate /= 2;
        }
        // Only retain compressed frames when the original stream fields agree.
        // Timing and loop fields are rewritten from the decode below.
        let sound = doc.root.get("m_vSound").ok_or("missing m_vSound")?;
        check_stream_fields(sound, effective_tail)?;
        let clean_u32 = u32::try_from(candidate_clean.len())
            .map_err(|_| "sanitized MP3 exceeds u32".to_string())?;
        let clean_sample_count = u32::try_from(
            decoded.pcm16_le.len() / (2 * decoded.channels.max(1) as usize),
        )
        .map_err(|_| "sanitized MP3 sample_count exceeds u32".to_string())?;
        if let Some(vs) = doc.root.get_mut("m_vSound") {
            vs.set_field(
                "m_nChannels",
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(decoded.channels),
                },
            )
            .map_err(|e| e.to_string())?;
            vs.set_field(
                "m_nRate",
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(decoded.sample_rate),
                },
            )
            .map_err(|e| e.to_string())?;
            vs.set_field(
                "m_nSampleCount",
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(clean_sample_count),
                },
            )
            .map_err(|e| e.to_string())?;
            vs.set_field(
                "m_flDuration",
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::Float(decoded.duration_secs as f32),
                },
            )
            .map_err(|e| e.to_string())?;
            vs.set_field(
                "m_nStreamingSize",
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(clean_u32),
                },
            )
            .map_err(|e| e.to_string())?;
            fix_loop_points(vs, clean_sample_count, 1)?;
        }
        let rebuilt_ctrl = doc
            .serialize(true)
            .map_err(|e| format!("failed to serialize disarmed MP3 CTRL KV3: {e}"))?;
        vrf.blocks[ctrl_idx].data = rebuilt_ctrl;
        vrf.trailing_data = candidate_clean.to_vec();
        let out = vrf.serialize().map_err(|e| e.to_string())?;
        if out.len() > max_slot_bytes {
            return Err(format!(
                "sanitized MP3 vsnd_c ({} B) exceeds slot capacity ({max_slot_bytes} B)",
                out.len()
            ));
        }
        check_vsnd_stream(&out)?;
        return Ok(out);
    }

    Err(format!("unsupported vsnd_c format '{fmt}'"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use glamour_vrf::vrf::{RESOURCE_HEADER_VERSION, VrfBlock};

    // Valid 0.324s stereo 16 kHz 24 kbps MP3 (440 Hz sine, ~-3.63 dBFS windowed RMS, peak ~31149).
    const LOUD_STEREO_MP3_HEX: &str = concat!(
        "fff338640005ec2d6e2fa48c010000034801400000069d924a009ce739ce739c1440c59185c131592204080100c244e0",
        "f83e7e200c707fc10838eefe8f3fca7bfa3dfd1dca2d0030c30c0001812437fff82409237dbbfb9262072730ec083c3a",
        "05f008d1f18d80b8d06c6432fff33864270c24c55e2acdd0000000034801800000281803e1a19a0186881828d459c282",
        "14110dff22a454c8bc5effc991cd1cd2911622dffe625d264c8bc5e31fffcba5d492321284bfe0d094240d55fffff831",
        "418b74ddd661804201518086050181960171819409c98444fff338641c08f03b2800efa4008000034801c000002be99b",
        "9c23a1ace62ed1880a2201857010e983981ae980260be98168020980400079080085ea77998834c8a5fffffa658a60a0",
        "46302665072656b866d22602981e4604f03ba60c78aec64836e2469a38e5060a6033a65afff338642b08503d20006ffd",
        "3200000348000000008b87185a6673a1266587462101e060b8380559cf24726725fffff89a420283c6864444a630c06a",
        "756604d0244608d846261330c4c6608f86c6cb71078619b85b26e0b967547d468ba9066c88a62201c060bc2008437534",
        "fff338643f09283d1e006ffd3200000348000000007223749ffffd5ffffffa95fffff7c490108074c0c70cdc583344eb",
        "c1cc11800b0c1ef0164c44402b8d62d0ba8eede0570c4e50784c17909e4c0a01cb0c02b0a302805288600c1b250c9dec",
        "01f885d13fffff52fffffc1cfff338644c08f43d1c006ffa34000003480000000034e75d45ee300e014302c030300908",
        "730cf127321f3a1341bf8d38b012431440c030600aa30581443036068307a040301800a4585dee5c0e0e4eea02808112",
        "31b0180c06030180000ffff3a303c1efcbeec50ba8cc4338fff338645b07c83d3200af180000000348014000001c28d8",
        "651006ae030ecc2f69b01882e0e0e540146c0303c93f5be0654f81a126166c0342ffe0624186fe181c1b058807ffe27b",
        "0b471398dd0d5e297fffc7c882e3264c8a0c71933ffff8b9c7193a39e41caa40c89957fffff33864730fd931752fccd0",
        "010000034801800000fffc819132d1364f9689b27e80000379771f9d5448912248e1c020100960a0125b333333204cf1",
        "282a1bc4a0a9ec1505b2a0a9eca82cfc15e5425d754c414d45342e305555555555555555555555555555555555555555",
        "fff338644b05ec3b6d1ce30c000000034801c00000555555555555555555555555555555555555555555555555555555",
        "555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555",
        "555555555555555555555555"
    );

    // Valid 0.324s stereo 16 kHz 24 kbps MP3 (440 Hz sine, ~-18.35 dBFS windowed RMS, peak ~5727).
    const QUIET_STEREO_MP3_HEX: &str = concat!(
        "fff33864000568016a8fa08c010000034801400000e01725fb6dc000f83e0f83ef1041f07c1004010a41f07c1f3f1006",
        "383fe0841c777f29e7f94f3fca7bfa3b950a808c0e08df3fcc26220604f48efe91263c459d2a0c6144a1d69ae61d291f",
        "6ca6061db819a16060838186fff338642b0c88c14000ce50000000034801800000520a032a0184741bf1a8724173c180",
        "8637fc50221521c39c32dff932454809911622dffe625d2e99178bc8fffe5d2ea40d09425ff0684a120695fffff7a915",
        "81200133f4cc300b4038301540c0303c403c303c817330a1fff338641d09503f1200efb0000000034801c00000867534",
        "0c853c369546e2312ec50030cd827d308803f73006c1c330368051300b00172100283000a6bcbc45cb59e5fffffa6622",
        "020464879a26269681aefe602481b06046035a60b389d86413638468b48ce8609402e665fff3386429081c3d0e006bfd",
        "32000003480000000008a06fb5166679da65a86461c0160a08848015fd024c4ce4fffff95a800381c6844443e624a868",
        "f2e60440208607e83ee61140b186571ecd06b7c0edc617285226c9b3a73271067ca4c66087661d0140a09c30004af588",
        "fff338643f08a03d0c006ffd320000034800000000e446f0ffffeafffff6ca480c403e60a386723019b276a0e6091005",
        "c60fe80ba623201686b6a8604781e02d0628583de60c1851660520ec4601685400c02ac430860d92884ef600fc42e89f",
        "ffffaafffffb0c0cbde8fc0dfff338645108f83d08006ffa3400000348000000000018c01e0090c0440128c01502f4c1",
        "1f064cc2dd138cc5855324cba20638c1ba0430c08a03b8c08006e8c0520258c0ac0180c02a00608800c4c75deeb88c9d",
        "baffd6cc340f8c3c0a3cc0702ad9083a0a070c521d8c4837fff338646009103d1a00afa4000000034801400000cf723d",
        "0c2c578de4774c945d8f252280c528101414912031712414238ec034d8880cb21d0b4bff03028340c1e030f7c2d7fff0",
        "6cf89cc4de189c64fffc67c4171c64a8a0c71fffe51173913311cf2265dffffc8193e6a4fff338646e0ff5313600ced4",
        "0000000348018000005c9f3526c9f3dfffffe5f27cf17cdcf199bd80279771fb55122448923870080402582804901415",
        "0541506a541505b1282a7b05416ca82a7b2a0b3f057950975a4c414d45342e30aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "fff338644505b427587ce308000000034801c00000aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "aaaaaaaaaaaaaaaaaaaaaaaa"
    );

    fn decode_hex(hex: &str) -> Vec<u8> {
        let (pairs, _) = hex.as_bytes().as_chunks::<2>();
        pairs
            .iter()
            .map(|pair| {
                let s = std::str::from_utf8(pair).unwrap();
                u8::from_str_radix(s, 16).unwrap()
            })
            .collect()
    }

    fn pcm16_peak_abs(pcm16_le: &[u8]) -> i32 {
        let (chunks, _) = pcm16_le.as_chunks::<2>();
        chunks
            .iter()
            .map(|c| i32::from(i16::from_le_bytes(*c)).abs())
            .max()
            .unwrap_or(0)
    }

    fn synth_sine_pcm16(
        sample_rate: u32,
        channels: u32,
        duration_secs: f64,
        freq_hz: f64,
        rms_dbfs: f64,
    ) -> Vec<u8> {
        // Sine peak amplitude = rms * sqrt(2).
        let peak_norm = (10f64.powf(rms_dbfs / 20.0) * std::f64::consts::SQRT_2).min(1.0);
        let frames = (sample_rate as f64 * duration_secs).round() as usize;
        let mut out = Vec::with_capacity(frames * channels as usize * 2);
        for i in 0..frames {
            let phase = 2.0 * std::f64::consts::PI * freq_hz * (i as f64) / (sample_rate as f64);
            let sample = (phase.sin() * peak_norm * 32767.0).round() as i16;
            for _ in 0..channels {
                out.extend_from_slice(&sample.to_le_bytes());
            }
        }
        out
    }

    fn build_vsnd_c(
        fmt: &str,
        rate: u32,
        channels: u32,
        sample_count: u32,
        duration_secs: f32,
        streaming_size: u32,
        tail: Vec<u8>,
    ) -> Vec<u8> {
        let mut vs_fields = vec![
            ("m_nFormat".into(), Kv3Node::string(fmt)),
            (
                "m_nRate".into(),
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(rate),
                },
            ),
            (
                "m_nChannels".into(),
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(channels),
                },
            ),
            (
                "m_nLoopStart".into(),
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::Int32(-1),
                },
            ),
            (
                "m_flDuration".into(),
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::Float(duration_secs),
                },
            ),
            (
                "m_nSampleCount".into(),
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(sample_count),
                },
            ),
            (
                "m_nStreamingSize".into(),
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(streaming_size),
                },
            ),
        ];
        if fmt == "PCM16" {
            vs_fields.push((
                "m_nBits".into(),
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(16),
                },
            ));
        }
        let doc = Kv3Document {
            format_guid: [0u8; 16],
            comp_method: 0,
            root: Kv3Node::object(vec![
                ("_class".into(), Kv3Node::string("CVoiceContainerDefault")),
                ("m_vSound".into(), Kv3Node::object(vs_fields)),
            ]),
        };
        let ctrl = doc.serialize(false).unwrap();
        VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![VrfBlock {
                tag: *b"CTRL",
                data: ctrl,
            }],
            trailing_data: tail,
        }
        .serialize()
        .unwrap()
    }

    fn sound_fields(bytes: &[u8]) -> Kv3Node {
        let resource = VrfResource::parse(bytes).unwrap();
        Kv3Document::parse(&resource.blocks[0].data).unwrap().root.get("m_vSound").unwrap().clone()
    }

    fn with_fields(bytes: &[u8], fields: &[(&str, Kv3Value)]) -> Vec<u8> {
        let mut resource = VrfResource::parse(bytes).unwrap();
        let mut doc = Kv3Document::parse(&resource.blocks[0].data).unwrap();
        let sound = doc.root.get_mut("m_vSound").unwrap();
        for &(key, ref value) in fields {
            sound.set_field(key, Kv3Node { flag: 0, value: value.clone() }).unwrap();
        }
        resource.blocks[0].data = doc.serialize(true).unwrap();
        resource.serialize().unwrap()
    }

    // Layer III silence with empty side information and no encoder delay.
    fn silence_mp3(rate: u32, channels: u32) -> Vec<u8> {
        let (version, bitrate_rate, samples) = match rate {
            22050 => (0xf3, 0x80, 576),
            44100 => (0xfb, 0x90, 1152),
            48000 => (0xfb, 0x94, 1152),
            _ => unreachable!(),
        };
        let mut frame = vec![0xff, version, bitrate_rate, if channels == 1 { 0xc0 } else { 0 }];
        frame.resize(mpeg_frame_length(&frame).unwrap(), 0);
        let data = frame.repeat(12);
        let count = 12 * samples;
        build_vsnd_c("MP3", rate, channels, count, count as f32 / rate as f32, data.len() as u32, data)
    }

    #[test]
    fn stream_matrix_matches_serial_and_two_workers() {
        let mut cases = Vec::new();
        for rate in [22050, 44100, 48000] {
            for channels in [1, 2] {
                let size = channels * 2000;
                for raw in [
                    silence_mp3(rate, channels),
                    build_vsnd_c("PCM16", rate, channels, 1000, 1000. / rate as f32, size, vec![0; size as usize]),
                ] {
                    check_vsnd_stream(&raw).unwrap();
                    let clean = disarm_vsnd_bytes(&raw, 65536, 1.).unwrap();
                    check_vsnd_stream(&clean).unwrap();
                    let sound = sound_fields(&clean);
                    assert_eq!(sound.get("m_nFormat").and_then(Kv3Node::as_str), Some("PCM16"));
                    assert_eq!(sound.get("m_nRate").and_then(kv3_usize), Some(rate as usize));
                    assert_eq!(sound.get("m_nChannels").and_then(kv3_usize), Some(channels as usize));
                    let mut short = raw.clone();
                    short.pop();
                    assert!(disarm_vsnd_bytes(&short, 65536, 1.).is_err());
                    cases.extend([raw, short]);
                }
            }
        }
        let validate = |batch: &[Vec<u8>]| batch.iter().map(|raw| {
            let files = std::collections::BTreeMap::from([("sounds/glamour/a/r0/sfx_sm_000.vsnd_c".into(), raw.clone())]);
            let report = crate::validator::validate_hero_files(&Default::default(), &files, None, None, None);
            (report.passed, report.violations.into_iter().map(|v| v.kind).collect::<Vec<_>>(),
             disarm_vsnd_bytes(raw, 65536, 1.))
        }).collect::<Vec<_>>();
        let serial = validate(&cases);
        assert!(serial.iter().enumerate().all(|(i, result)| result.0 == (i % 2 == 0)));
        let (first, second) = cases.split_at(cases.len() / 2);
        let parallel = std::thread::scope(|scope| {
            let other = scope.spawn(|| validate(second));
            let mut result = validate(first);
            result.extend(other.join().unwrap());
            result
        });
        assert!(serial == parallel);
    }

    #[test]
    fn invalid_duration_and_loop_end_are_rejected_or_repaired() {
        let raw = build_vsnd_c("PCM16", 8000, 1, 800, 0.1, 1600, vec![0; 1600]);
        for (field, value) in [
            ("m_flDuration", Kv3Value::Double(f64::MAX)),
            ("m_flDuration", Kv3Value::Float(f32::NAN)),
            ("m_flDuration", Kv3Value::Float(0.09)),
            ("m_nLoopStart", Kv3Value::UInt64(u64::MAX)),
            ("m_nLoopEnd", Kv3Value::UInt32(u32::MAX)),
            ("m_nLoopEnd", Kv3Value::Int32(-2)),
            ("m_nSampleCount", Kv3Value::UInt32(1)),
        ] {
            let bad = with_fields(&raw, &[(field, value)]);
            assert!(check_vsnd_stream(&bad).is_err(), "{field}");
            let files = std::collections::BTreeMap::from([("sounds/glamour/a/r0/sfx_sm_000.vsnd_c".into(), bad.clone())]);
            let report = crate::validator::validate_hero_files(&Default::default(), &files, None, None, None);
            assert!(!report.passed, "{field}");
            let clean = disarm_vsnd_bytes(&bad, 4096, 1.).unwrap();
            check_vsnd_stream(&clean).unwrap();
        }
        let reversed = with_fields(&raw, &[("m_nLoopStart", Kv3Value::Int32(400)),
            ("m_nLoopEnd", Kv3Value::Int32(100))]);
        assert!(check_vsnd_stream(&reversed).is_err());
        check_vsnd_stream(&disarm_vsnd_bytes(&reversed, 4096, 1.).unwrap()).unwrap();
        for fmt in ["MP3", "PCM16", "ADPCM"] {
            let empty = build_vsnd_c(fmt, 44100, 1, 0, 0., 0, vec![]);
            assert!(check_vsnd_stream(&empty).is_err());
            assert!(disarm_vsnd_bytes(&empty, 4096, 1.).is_err());
        }
        let unsupported = with_fields(&raw, &[("m_nFormat", Kv3Value::String("ADPCM".into()))]);
        assert!(disarm_vsnd_bytes(&unsupported, 4096, 1.).is_err());
        let mut duplicate = VrfResource::parse(&raw).unwrap();
        duplicate.blocks.push(duplicate.blocks[0].clone());
        assert!(check_vsnd_stream(&duplicate.serialize().unwrap()).is_err());
    }

    #[test]
    fn downsample_scales_both_loop_points() {
        let raw = with_fields(&silence_mp3(44100, 2), &[
            ("m_nLoopStart", Kv3Value::Int32(2200)), ("m_nLoopEnd", Kv3Value::Int32(13000)),
        ]);
        let clean = disarm_vsnd_bytes(&raw, 16000, 1.).unwrap();
        check_vsnd_stream(&clean).unwrap();
        let sound = sound_fields(&clean);
        for (key, expected) in [("m_nRate", 22050), ("m_nLoopStart", 1100), ("m_nLoopEnd", 6500)] {
            assert_eq!(sound.get(key).and_then(kv3_usize), Some(expected));
        }
    }

    #[test]
    fn mp3_checks_complete_frames_and_duration_before_returning_pcm() {
        let raw = silence_mp3(48000, 1);
        let mut short = VrfResource::parse(&raw).unwrap();
        let frame = &short.trailing_data[..mpeg_frame_length(&short.trailing_data).unwrap()];
        assert!(mp3_samples(&frame.repeat(20_001), 48000, 1).is_err());
        short.trailing_data.pop();
        let short = with_fields(&short.serialize().unwrap(), &[
            ("m_nStreamingSize", Kv3Value::UInt32(short.trailing_data.len() as u32)),
        ]);
        assert!(check_vsnd_stream(&short).is_err());
        assert!(disarm_vsnd_bytes(&short, 65536, 1.).is_err());
        assert!(disarm_vsnd_bytes(&raw, 65536, 0.1).is_err());
        for key in ["m_nRate", "m_nChannels", "m_nSampleCount"] {
            let bad = with_fields(&raw, &[(key, Kv3Value::UInt32(u32::MAX))]);
            assert!(check_vsnd_stream(&bad).is_err());
            let clean = disarm_vsnd_bytes(&bad, 65536, 1.).unwrap();
            check_vsnd_stream(&clean).unwrap();
        }
    }

    fn framed_mp3(frames: usize, count: u32) -> Vec<u8> {
        let mut frame = vec![0xff, 0xfb, 0x90, 0];
        frame.resize(mpeg_frame_length(&frame).unwrap(), 0);
        let data = frame.repeat(frames);
        build_vsnd_c("MP3", 44100, 2, count, count as f32 / 44100., data.len() as u32, data)
    }

    #[test]
    fn mp3_padding_allows_stock_delay_but_not_missing_samples() {
        check_vsnd_stream(&framed_mp3(12, 12 * 1152 - 3455)).unwrap();
        assert!(check_vsnd_stream(&framed_mp3(12, 12 * 1152 + 1)).is_err());
    }

    #[test]
    fn mp3_scan_accepts_stock_music_and_bounds_frame_work() {
        check_vsnd_stream(&framed_mp3(28_276, 32_570_982)).unwrap();
        let frames = MAX_STREAM_FRAMES + 1;
        assert!(check_vsnd_stream(&framed_mp3(frames, frames as u32 * 1152)).is_err());
    }

    #[test]
    fn composites_must_have_no_stream() {
        let raw = build_vsnd_c("PCM16", 0, 0, 0, 0., 0, vec![]);
        let mut resource = VrfResource::parse(&raw).unwrap();
        let mut doc = Kv3Document::parse(&resource.blocks[0].data).unwrap();
        doc.root.set_field("_class", Kv3Node::string("CVoiceContainerLoopTrigger")).unwrap();
        resource.blocks[0].data = doc.serialize(false).unwrap();
        let empty = resource.serialize().unwrap();
        check_vsnd_stream(&empty).unwrap();
        let missing = with_fields(&empty, &[("m_nStreamingSize", Kv3Value::UInt32(1))]);
        assert!(check_vsnd_stream(&missing).is_err());
        resource.trailing_data.push(1);
        assert!(check_vsnd_stream(&resource.serialize().unwrap()).is_err());
    }

    #[test]
    fn oversized_loop_end_passes_playback_and_is_reset_on_rebuild() {
        let mp3 = with_fields(&framed_mp3(120, 135_835), &[
            ("m_nLoopStart", Kv3Value::Int32(0)),
            ("m_nLoopEnd", Kv3Value::Int32(150_816)),
        ]);
        let pcm = with_fields(&build_vsnd_c("PCM16", 8000, 1, 800, 0.1, 1600, vec![0; 1600]),
            &[("m_nLoopEnd", Kv3Value::Int32(800))]);
        for (raw, cap, format) in [
            (&pcm, 4096, "PCM16"),
            (&mp3, 1024 * 1024, "PCM16"),
            (&mp3, mp3.len() + 256, "MP3"),
        ] {
            check_vsnd_stream(raw).unwrap();
            let clean = disarm_vsnd_bytes(raw, cap, 5.).unwrap();
            check_vsnd_stream(&clean).unwrap();
            let sound = sound_fields(&clean);
            assert_eq!(sound.get("m_nFormat").and_then(Kv3Node::as_str), Some(format));
            assert_eq!(sound.get("m_nLoopEnd").and_then(kv3_usize), Some(0));
        }
    }

    fn mp3_padding(raw: &[u8]) -> Option<i64> {
        let resource = VrfResource::parse(raw).ok()?;
        let ctrl = resource.blocks.iter().find(|b| &b.tag == b"CTRL")?;
        let doc = Kv3Document::parse(&ctrl.data).ok()?;
        let sound = doc.root.get("m_vSound")?;
        if sound.get("m_nFormat")?.as_str()? != "MP3" {
            return None;
        }
        let number = |key| sound.get(key).and_then(kv3_usize);
        let stream = resource.trailing_data.get(..number("m_nStreamingSize")?)?;
        let samples = count_mp3_samples(stream, number("m_nRate")?, number("m_nChannels")?, MAX_STREAM_FRAMES).ok()?;
        Some(samples as i64 - number("m_nSampleCount")? as i64)
    }

    #[test]
    fn survey_vsnd_streams() {
        for var in [
            "GLAMOUR_TEST_STOCK_VPK",
            "GLAMOUR_TEST_SOUND_PACK",
            "GLAMOUR_TEST_SOUND_PACK_B",
            "GLAMOUR_TEST_FULL_MOD",
        ] {
            let Some(file) = glamour_vrf::env_test_vpk_path(var) else {
                eprintln!("Skipping sound survey without {var}");
                return;
            };
            let pack = glamour_vrf::vpk::VpkArchive::open(file).unwrap();
            let mut errors = std::collections::BTreeMap::<String, Vec<&str>>::new();
            let mut padding = Vec::new();
            let mut total = 0;
            for path in pack.entries.keys().filter(|p| p.ends_with(".vsnd_c")) {
                total += 1;
                let raw = pack.read_entry(path).unwrap();
                if let Some(delta) = mp3_padding(&raw) {
                    padding.push(delta);
                }
                if let Err(mut reason) = check_vsnd_stream(&raw) {
                    if reason.starts_with("MP3 sample count ") {
                        reason = "MP3 sample count mismatch".into();
                    }
                    errors.entry(reason).or_default().push(path);
                }
            }
            padding.sort_unstable();
            eprintln!("{var} total={total} MP3={}", padding.len());
            if !padding.is_empty() {
                let quantiles = [0, 25, 50, 75, 95, 99, 100].map(|p| padding[(padding.len() - 1) * p / 100]);
                eprintln!("padding min/p25/p50/p75/p95/p99/max {quantiles:?}");
            }
            for (reason, paths) in &errors {
                eprintln!("{reason} {} {:?}", paths.len(), &paths[..paths.len().min(3)]);
            }
            assert!(total > 0);
            if var == "GLAMOUR_TEST_STOCK_VPK" {
                assert!(errors.is_empty(), "stock sound validation failed");
            }
        }
    }

    #[test]
    fn sound_pack_disarm_is_byte_stable() {
        for var in ["GLAMOUR_TEST_SOUND_PACK", "GLAMOUR_TEST_SOUND_PACK_B"] {
            let Some(file) = glamour_vrf::env_test_vpk_path(var) else { continue };
            let pack = glamour_vrf::vpk::VpkArchive::open(file).unwrap();
            let mut checked = 0;
            for path in pack.entries.keys().filter(|p| p.ends_with(".vsnd_c")) {
                let raw = pack.read_entry(path).unwrap();
                let disarm = |bytes: &[u8]| disarm_vsnd_bytes(bytes, 32 * 1024 * 1024, 600.)
                    .unwrap_or_else(|e| panic!("{var} {path}: {e}"));
                check_vsnd_stream(&raw).unwrap_or_else(|e| panic!("{var} {path}: {e}"));
                let clean = disarm(&raw);
                check_vsnd_stream(&clean).unwrap_or_else(|e| panic!("{var} {path}: {e}"));
                assert!(disarm(&raw) == clean, "unstable output for {var} {path}");
                assert!(disarm(&clean) == clean, "second pass changed {var} {path}");
                checked += 1;
            }
            eprintln!("{var} verified {checked} clips");
            assert_eq!(checked, 7385);
        }
    }

    #[test]
    fn normalize_and_limit_leaves_quiet_normal_audio_bit_identical() {
        // 1. Standard -18 dBFS sine wave (mono & stereo) passes through untouched.
        for channels in [1u32, 2u32] {
            let orig = synth_sine_pcm16(44100, channels, 0.8, 440.0, -18.0);
            let mut buf = orig.clone();
            let attenuated = normalize_and_limit_pcm16(&mut buf, 44100, channels);
            assert!(!attenuated, "quiet -18 dBFS audio must not be attenuated");
            assert_eq!(buf, orig, "quiet -18 dBFS audio must be bit-identical");
        }

        // 2. Quiet -18 dBFS audio with isolated peaks below -1.5 dBFS (e.g. -2.0 dBFS = 26030) stays bit-identical.
        let mut orig = synth_sine_pcm16(44100, 1, 0.6, 440.0, -18.0);
        for idx in [100usize, 101, 5000, 5001] {
            let val: i16 = if idx % 2 == 0 { 26030 } else { -26030 };
            orig[idx * 2..idx * 2 + 2].copy_from_slice(&val.to_le_bytes());
        }
        let mut buf = orig.clone();
        assert!(pcm16_windowed_peak_rms_dbfs(&buf, 44100, 1) < -12.0);
        let attenuated = normalize_and_limit_pcm16(&mut buf, 44100, 1);
        assert!(!attenuated, "audio with peaks below -1.5 dBFS must pass through unchanged");
        assert_eq!(buf, orig);

        // 3. Degenerate / silent slices never panic and return false.
        let mut empty = Vec::new();
        assert!(!normalize_and_limit_pcm16(&mut empty, 0, 0));
        let mut odd = vec![0x7Fu8];
        assert!(!normalize_and_limit_pcm16(&mut odd, 44100, 1));
        let mut silence = vec![0u8; 4096];
        assert!(!normalize_and_limit_pcm16(&mut silence, 44100, 2));
        assert!(silence.iter().all(|&b| b == 0));
    }

    #[test]
    fn normalize_and_limit_attenuates_loud_rms_and_full_scale_spikes() {
        // 1. Loud -5 dBFS sine wave -> attenuated cleanly to <= -11.5 dBFS windowed RMS, idempotent on second pass.
        let mut loud_sine = synth_sine_pcm16(44100, 2, 0.8, 440.0, -5.0);
        assert!(pcm16_windowed_peak_rms_dbfs(&loud_sine, 44100, 2) > -5.5);
        assert!(normalize_and_limit_pcm16(&mut loud_sine, 44100, 2));
        let after_rms = pcm16_windowed_peak_rms_dbfs(&loud_sine, 44100, 2);
        let after_peak = pcm16_peak_abs(&loud_sine);
        assert!(
            (-12.5..=-11.5).contains(&after_rms),
            "expected -5 dBFS sine to normalize near -12 dBFS, got {after_rms:.2} dBFS"
        );
        assert!(after_peak <= 27600, "peak {after_peak} exceeded 27600 ceiling");
        let snapshot = loud_sine.clone();
        assert!(
            !normalize_and_limit_pcm16(&mut loud_sine, 44100, 2),
            "second pass must be idempotent"
        );
        assert_eq!(loud_sine, snapshot);

        // 2. Full-scale 0 dBFS square wave (+32767 / -32768) -> no overflow on i16::MIN, <= -11.5 dBFS RMS & <= 27600 peak.
        let mut square = Vec::with_capacity(44100 * 2);
        for i in 0..22050usize {
            let s: i16 = if (i / 32).is_multiple_of(2) {
                i16::MAX
            } else {
                i16::MIN
            };
            square.extend_from_slice(&s.to_le_bytes());
        }
        assert!(normalize_and_limit_pcm16(&mut square, 44100, 1));
        assert!(pcm16_windowed_peak_rms_dbfs(&square, 44100, 1) <= -11.5);
        assert!(pcm16_peak_abs(&square) <= 27600);

        // 3. Silence-padded 0 dBFS ear-rape burst (2s silence + 0.3s square wave).
        let mut burst = vec![0u8; 2 * 16000 * 2];
        for i in 0..(16000 * 3 / 10) {
            let s: i16 = if i % 2 == 0 { i16::MAX } else { i16::MIN };
            burst.extend_from_slice(&s.to_le_bytes());
        }
        assert!(normalize_and_limit_pcm16(&mut burst, 16000, 1));
        assert!(pcm16_windowed_peak_rms_dbfs(&burst, 16000, 1) <= -11.5);
        assert!(pcm16_peak_abs(&burst) <= 27600);
        assert!(burst[..16000 * 2].iter().all(|&b| b == 0), "silence prefix must remain exact zero");

        // 4. Quiet -18 dBFS audio with isolated instantaneous 0 dBFS spikes (+32767 / -32768):
        //    RMS stays < -12 dBFS, so soft peak limiter catches spikes while preserving quiet body.
        let orig_quiet = synth_sine_pcm16(44100, 1, 0.6, 440.0, -18.0);
        let mut spiky = orig_quiet.clone();
        for idx in [1000usize, 1001, 1002, 1003] {
            let s: i16 = if idx % 2 == 0 { i16::MAX } else { i16::MIN };
            spiky[idx * 2..idx * 2 + 2].copy_from_slice(&s.to_le_bytes());
        }
        assert!(pcm16_windowed_peak_rms_dbfs(&spiky, 44100, 1) < -12.0);
        assert!(normalize_and_limit_pcm16(&mut spiky, 44100, 1));
        let limited_peak = pcm16_peak_abs(&spiky);
        assert!(
            limited_peak <= 27600,
            "isolated 0 dBFS spike must be limited <= 27600, got {limited_peak}"
        );
        assert!(pcm16_windowed_peak_rms_dbfs(&spiky, 44100, 1) <= -11.5);
        assert_eq!(
            &spiky[20_000..24_000],
            &orig_quiet[20_000..24_000],
            "unaffected quiet samples below soft knee must remain bit-identical"
        );

        // 5. Combined -11 dBFS RMS + 0 dBFS spike triggers BOTH RMS attenuation and soft peak ceiling.
        let mut combined = synth_sine_pcm16(44100, 1, 0.6, 440.0, -11.0);
        combined[2000..2002].copy_from_slice(&i16::MAX.to_le_bytes());
        combined[2002..2004].copy_from_slice(&i16::MIN.to_le_bytes());
        assert!(normalize_and_limit_pcm16(&mut combined, 44100, 1));
        assert!(pcm16_windowed_peak_rms_dbfs(&combined, 44100, 1) <= -11.5);
        assert!(pcm16_peak_abs(&combined) <= 27600);
    }

    #[test]
    fn disarm_vsnd_bytes_limits_loud_pcm16_and_preserves_quiet_pcm16() {
        let rate = 44100u32;

        // Quiet PCM16 passes through CDR with bit-identical payload.
        let quiet_pcm = synth_sine_pcm16(rate, 1, 0.5, 440.0, -18.0);
        let quiet_vsnd = build_vsnd_c(
            "PCM16",
            rate,
            1,
            (quiet_pcm.len() / 2) as u32,
            0.5,
            quiet_pcm.len() as u32,
            quiet_pcm.clone(),
        );
        let disarmed_quiet = disarm_vsnd_bytes(&quiet_vsnd, 512 * 1024, 15.0).unwrap();
        let parsed_quiet = VrfResource::parse(&disarmed_quiet).unwrap();
        assert_eq!(parsed_quiet.trailing_data, quiet_pcm);

        // Loud -5 dBFS PCM16 with appended junk gets trimmed + attenuated without truncating valid samples.
        let loud_pcm = synth_sine_pcm16(rate, 2, 0.5, 440.0, -5.0);
        let declared_len = loud_pcm.len();
        let mut loud_with_junk = loud_pcm;
        loud_with_junk.extend_from_slice(b"TRAILING_JUNK_BYTES");
        let loud_vsnd = build_vsnd_c(
            "PCM16",
            rate,
            2,
            (declared_len / 4) as u32,
            0.5,
            declared_len as u32,
            loud_with_junk,
        );
        let disarmed_loud = disarm_vsnd_bytes(&loud_vsnd, 512 * 1024, 15.0).unwrap();
        let parsed_loud = VrfResource::parse(&disarmed_loud).unwrap();
        assert_eq!(parsed_loud.trailing_data.len(), declared_len);
        assert!(pcm16_windowed_peak_rms_dbfs(&parsed_loud.trailing_data, rate, 2) <= -11.5);
        assert!(pcm16_peak_abs(&parsed_loud.trailing_data) <= 27600);

        // Full-scale 0 dBFS square-wave PCM16 is neutralized by CDR and passes validator cleanly.
        let mut ear_rape_pcm = Vec::with_capacity(16000 * 2);
        for i in 0..8000usize {
            let s: i16 = if i % 2 == 0 { i16::MAX } else { i16::MIN };
            ear_rape_pcm.extend_from_slice(&s.to_le_bytes());
        }
        let ear_rape_vsnd = build_vsnd_c(
            "PCM16",
            16000,
            1,
            8000,
            0.5,
            ear_rape_pcm.len() as u32,
            ear_rape_pcm.clone(),
        );
        let disarmed_er = disarm_vsnd_bytes(&ear_rape_vsnd, 512 * 1024, 15.0).unwrap();
        let parsed_er = VrfResource::parse(&disarmed_er).unwrap();
        assert_eq!(parsed_er.trailing_data.len(), ear_rape_pcm.len());
        assert!(pcm16_windowed_peak_rms_dbfs(&parsed_er.trailing_data, 16000, 1) <= -11.5);
        assert!(pcm16_peak_abs(&parsed_er.trailing_data) <= 27600);
        let mut files = std::collections::BTreeMap::new();
        files.insert("sounds/glamour/a/r0/sfx_sm_000.vsnd_c".to_string(), disarmed_er);
        let rep = crate::validator::validate_hero_files(
            &crate::validator::SafetyPolicy::default(),
            &files,
            None,
            None,
            None,
        );
        assert!(
            rep.passed,
            "CDR-limited PCM16 must pass safety validator cleanly, got {:?}",
            rep.violations
        );
    }

    #[test]
    fn disarm_vsnd_bytes_limits_loud_mp3_across_stereo_and_mono_downmix_paths() {
        // 1. Quiet stereo MP3 (-18.35 dBFS windowed RMS) reconstructs to canonical stereo PCM16 without attenuation.
        let quiet_mp3 = decode_hex(QUIET_STEREO_MP3_HEX);
        let raw_quiet = decode_and_verify_mp3(&quiet_mp3, 15.0).unwrap();
        assert!(
            pcm16_windowed_peak_rms_dbfs(&raw_quiet.pcm16_le, raw_quiet.sample_rate, raw_quiet.channels)
                < -12.0
        );
        let quiet_vsnd = build_vsnd_c(
            "MP3",
            raw_quiet.sample_rate,
            raw_quiet.channels,
            (raw_quiet.pcm16_le.len() / (2 * raw_quiet.channels as usize)) as u32,
            raw_quiet.duration_secs as f32,
            quiet_mp3.len() as u32,
            quiet_mp3,
        );
        let disarmed_quiet = disarm_vsnd_bytes(&quiet_vsnd, 64 * 1024, 15.0).unwrap();
        let vrf_quiet = VrfResource::parse(&disarmed_quiet).unwrap();
        assert_eq!(
            vrf_quiet.trailing_data, raw_quiet.pcm16_le,
            "quiet MP3 CDR output must not be attenuated or altered"
        );

        // 2. Loud stereo MP3 (-3.63 dBFS windowed RMS, peak ~31149):
        let loud_mp3 = decode_hex(LOUD_STEREO_MP3_HEX);
        let raw_loud = decode_and_verify_mp3(&loud_mp3, 15.0).unwrap();
        assert_eq!(raw_loud.channels, 2);
        let raw_win_rms =
            pcm16_windowed_peak_rms_dbfs(&raw_loud.pcm16_le, raw_loud.sample_rate, raw_loud.channels);
        let raw_peak = pcm16_peak_abs(&raw_loud.pcm16_le);
        assert!(raw_win_rms > -5.0, "expected loud MP3 fixture > -5 dBFS, got {raw_win_rms:.2}");
        assert!(raw_peak > 28000, "expected loud MP3 fixture peak > 28000, got {raw_peak}");

        let loud_vsnd = build_vsnd_c(
            "MP3",
            raw_loud.sample_rate,
            raw_loud.channels,
            (raw_loud.pcm16_le.len() / 4) as u32,
            raw_loud.duration_secs as f32,
            loud_mp3.len() as u32,
            loud_mp3,
        );

        // 2a. Native stereo PCM16 reconstruction path.
        let disarmed_stereo = disarm_vsnd_bytes(&loud_vsnd, 64 * 1024, 15.0).unwrap();
        let vrf_stereo = VrfResource::parse(&disarmed_stereo).unwrap();
        let ctrl_stereo = vrf_stereo.blocks.iter().find(|b| &b.tag == b"CTRL").unwrap();
        let doc_stereo = Kv3Document::parse(&ctrl_stereo.data).unwrap();
        assert_eq!(
            doc_stereo
                .root
                .get("m_vSound")
                .and_then(|v| v.get("m_nFormat"))
                .and_then(Kv3Node::as_str),
            Some("PCM16")
        );
        assert_eq!(
            doc_stereo
                .root
                .get("m_vSound")
                .and_then(|v| v.get("m_nChannels"))
                .map(|n| &n.value),
            Some(&Kv3Value::UInt32(2))
        );
        assert_eq!(vrf_stereo.trailing_data.len(), raw_loud.pcm16_le.len());
        let stereo_rms = pcm16_windowed_peak_rms_dbfs(
            &vrf_stereo.trailing_data,
            raw_loud.sample_rate,
            2,
        );
        let stereo_peak = pcm16_peak_abs(&vrf_stereo.trailing_data);
        assert!(
            stereo_rms <= -11.5,
            "stereo MP3 CDR output RMS {stereo_rms:.2} dBFS exceeded -11.5 dBFS"
        );
        assert!(
            stereo_peak <= 27600,
            "stereo MP3 CDR output peak {stereo_peak} exceeded 27600"
        );

        // 2b. Tight slot forces mono downmix PCM16 fallback (stereo ~20.7 KiB > 14 KiB > mono ~10.4 KiB).
        let mono_slot_cap = (raw_loud.pcm16_le.len() / 2) + 4096;
        assert!(mono_slot_cap < raw_loud.pcm16_le.len());
        let disarmed_mono = disarm_vsnd_bytes(&loud_vsnd, mono_slot_cap, 15.0).unwrap();
        assert!(disarmed_mono.len() <= mono_slot_cap);
        let vrf_mono = VrfResource::parse(&disarmed_mono).unwrap();
        let ctrl_mono = vrf_mono.blocks.iter().find(|b| &b.tag == b"CTRL").unwrap();
        let doc_mono = Kv3Document::parse(&ctrl_mono.data).unwrap();
        assert_eq!(
            doc_mono
                .root
                .get("m_vSound")
                .and_then(|v| v.get("m_nFormat"))
                .and_then(Kv3Node::as_str),
            Some("PCM16")
        );
        assert_eq!(
            doc_mono
                .root
                .get("m_vSound")
                .and_then(|v| v.get("m_nChannels"))
                .map(|n| &n.value),
            Some(&Kv3Value::UInt32(1))
        );
        assert_eq!(vrf_mono.trailing_data.len(), raw_loud.pcm16_le.len() / 2);
        let mono_rms =
            pcm16_windowed_peak_rms_dbfs(&vrf_mono.trailing_data, raw_loud.sample_rate, 1);
        let mono_peak = pcm16_peak_abs(&vrf_mono.trailing_data);
        assert!(
            mono_rms <= -11.5,
            "mono downmix MP3 CDR output RMS {mono_rms:.2} dBFS exceeded -11.5 dBFS"
        );
        assert!(
            mono_peak <= 27600,
            "mono downmix MP3 CDR output peak {mono_peak} exceeded 27600"
        );
    }

    #[test]
    fn disarm_clamps_oob_loop_start_on_both_pcm16_and_sanitized_mp3_paths() {
        let mp3_bytes = decode_hex(QUIET_STEREO_MP3_HEX);
        let decoded = decode_and_verify_mp3(&mp3_bytes, 15.0).unwrap();
        let actual_frames = (decoded.pcm16_le.len() / (2 * decoded.channels as usize)) as u32;
        let oob_loop_start = (actual_frames + 500) as i32;

        // Build an MP3 vsnd_c whose m_nLoopStart exceeds the decoded gapless sample count.
        let mut vsnd_bytes = build_vsnd_c(
            "MP3",
            decoded.sample_rate,
            decoded.channels,
            actual_frames + 1000,
            decoded.duration_secs as f32,
            mp3_bytes.len() as u32,
            mp3_bytes,
        );
        let mut vrf = VrfResource::parse(&vsnd_bytes).unwrap();
        let ctrl_idx = vrf.blocks.iter().position(|b| &b.tag == b"CTRL").unwrap();
        let mut doc = Kv3Document::parse(&vrf.blocks[ctrl_idx].data).unwrap();
        doc.root
            .get_mut("m_vSound")
            .unwrap()
            .set_field(
                "m_nLoopStart",
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::Int32(oob_loop_start),
                },
            )
            .unwrap();
        vrf.blocks[ctrl_idx].data = doc.serialize(true).unwrap();
        vsnd_bytes = vrf.serialize().unwrap();

        // 1. PCM16 reconstruction path must clamp m_nLoopStart < m_nSampleCount.
        let disarmed_pcm = disarm_vsnd_bytes(&vsnd_bytes, 64 * 1024, 15.0).unwrap();
        let vrf_pcm = VrfResource::parse(&disarmed_pcm).unwrap();
        let doc_pcm = Kv3Document::parse(
            &vrf_pcm.blocks.iter().find(|b| &b.tag == b"CTRL").unwrap().data,
        )
        .unwrap();
        let vs_pcm = doc_pcm.root.get("m_vSound").unwrap();
        assert_eq!(
            vs_pcm.get("m_nLoopStart").map(|n| &n.value),
            Some(&Kv3Value::Int32(0))
        );

        // 2. Sanitized MP3 fallback path (tight slot cap) must also clamp m_nLoopStart < m_nSampleCount.
        let tight_cap = vsnd_bytes.len() + 256;
        assert!(disarm_vsnd_bytes(&vsnd_bytes, tight_cap, 15.0).is_err());
        doc.root.get_mut("m_vSound").unwrap().set_field("m_nSampleCount", Kv3Node {
            flag: 0, value: Kv3Value::UInt32(actual_frames),
        }).unwrap();
        vrf.blocks[ctrl_idx].data = doc.serialize(true).unwrap();
        let corrected = vrf.serialize().unwrap();
        let disarmed_mp3 = disarm_vsnd_bytes(&corrected, tight_cap, 15.0).unwrap();
        let vrf_mp3 = VrfResource::parse(&disarmed_mp3).unwrap();
        let doc_mp3 = Kv3Document::parse(
            &vrf_mp3.blocks.iter().find(|b| &b.tag == b"CTRL").unwrap().data,
        )
        .unwrap();
        let vs_mp3 = doc_mp3.root.get("m_vSound").unwrap();
        assert_eq!(
            vs_mp3.get("m_nLoopStart").map(|n| &n.value),
            Some(&Kv3Value::Int32(0))
        );
    }
    #[test]
    fn rejects_rate_or_channel_switch_after_first_frame() {
        let mut stream = decode_hex(QUIET_STEREO_MP3_HEX);
        let decoded = decode_and_verify_mp3(&stream, 15.0).unwrap();
        let check = |bytes: &[u8]| mp3_samples(bytes, decoded.sample_rate as usize, decoded.channels as usize);
        assert!(check(&stream).is_ok());
        let second = mpeg_frame_length(&stream).unwrap();
        stream[second + 2] ^= 4;
        assert!(check(&stream).is_err());
        stream[second + 2] ^= 4;
        stream[second + 3] |= 0xc0;
        assert!(check(&stream).is_err());
    }

}
