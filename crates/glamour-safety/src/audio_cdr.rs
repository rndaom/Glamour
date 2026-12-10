//! Memory-safe Rust audio verification and Content Disarm & Reconstruction (CDR).
//!
//! Decodes untrusted MP3 bitstreams completely in pure Rust (`symphonia`) before any
//! audio bytes reach Deadlock's C++ `soundsystem.dll`, measuring true decoded RMS dBFS
//! loudness and duration (closing MP3 ear-rape and header-spoofing bypasses) and
//! reconstructing clean canonical `PCM16` `.vsnd_c` payloads whenever they fit the slot.

use std::io::Cursor;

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
            enable_gapless: true,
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

/// Content Disarm & Reconstruction (CDR) for untrusted peer `.vsnd_c` audio:
/// - Strips unexpected VRF blocks (keeping only `CTRL`, `DATA`, `RED2`, `RERL`).
/// - Trims trailing garbage past `m_nStreamingSize` on `PCM16` inputs.
/// - Re-encodes decoded `MP3` bitstreams into clean canonical `PCM16` whenever the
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
    let kv3_usize = |n: &Kv3Node| -> Option<usize> {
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
    };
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
        vrf.trailing_data.truncate(declared_streaming_size);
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
        let decoded = decode_and_verify_mp3(effective_tail, max_duration_secs)?;

        let try_build_pcm = |pcm_bytes: Vec<u8>, ch: u32| -> Result<Vec<u8>, String> {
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
                        value: Kv3Value::UInt32(decoded.sample_rate),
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
                        value: Kv3Value::Float(decoded.duration_secs as f32),
                    },
                )
                .map_err(|e| e.to_string())?;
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
            let serialized = try_build_pcm(decoded.pcm16_le.clone(), decoded.channels)?;
            if serialized.len() <= max_slot_bytes {
                return Ok(serialized);
            }
        }

        // 2. If stereo exceeded `max_slot_bytes`, try mono downmix PCM16.
        if decoded.channels == 2 && (decoded.pcm16_le.len() / 2) < max_slot_bytes {
            let mut mono = Vec::with_capacity(decoded.pcm16_le.len() / 2);
            let (frames, _) = decoded.pcm16_le.as_chunks::<4>();
            for frame in frames {
                let l = i16::from_le_bytes([frame[0], frame[1]]) as i32;
                let r = i16::from_le_bytes([frame[2], frame[3]]) as i32;
                let avg = ((l + r) / 2) as i16;
                mono.extend_from_slice(&avg.to_le_bytes());
            }
            let serialized = try_build_pcm(mono, 1u32)?;
            if serialized.len() <= max_slot_bytes {
                return Ok(serialized);
            }
        }

        // 3. Sanitized MP3 fallback: strip ID3v2 header + trailing ID3v1/APEv2/junk, verify
        //    the trimmed bitstream still decodes cleanly (fail closed if trimming fails),
        //    rewrite all audio header fields from the verified decode, and enforce `max_slot_bytes`.
        let stripped_head = strip_leading_id3v2(effective_tail)?;
        let candidate_clean = trim_trailing_mp3_junk(stripped_head);
        if candidate_clean.is_empty() {
            return Err("sanitized MP3 stream empty after trimming trailing metadata".into());
        }
        let clean_decoded = decode_and_verify_mp3(candidate_clean, max_duration_secs)?;
        let clean_vec = candidate_clean.to_vec();
        let clean_u32 = u32::try_from(clean_vec.len())
            .map_err(|_| "sanitized MP3 exceeds u32".to_string())?;
        let clean_sample_count = u32::try_from(
            clean_decoded.pcm16_le.len() / (2 * clean_decoded.channels.max(1) as usize),
        )
        .map_err(|_| "sanitized MP3 sample_count exceeds u32".to_string())?;
        if let Some(vs) = doc.root.get_mut("m_vSound") {
            vs.set_field(
                "m_nChannels",
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(clean_decoded.channels),
                },
            )
            .map_err(|e| e.to_string())?;
            vs.set_field(
                "m_nRate",
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(clean_decoded.sample_rate),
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
                    value: Kv3Value::Float(clean_decoded.duration_secs as f32),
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
        }
        let rebuilt_ctrl = doc
            .serialize(true)
            .map_err(|e| format!("failed to serialize disarmed MP3 CTRL KV3: {e}"))?;
        vrf.blocks[ctrl_idx].data = rebuilt_ctrl;
        vrf.trailing_data = clean_vec;
        let out = vrf.serialize().map_err(|e| e.to_string())?;
        if out.len() > max_slot_bytes {
            return Err(format!(
                "sanitized MP3 vsnd_c ({} B) exceeds slot capacity ({max_slot_bytes} B)",
                out.len()
            ));
        }
        return Ok(out);
    }

    Err(format!("unsupported vsnd_c format '{fmt}'"))
}
