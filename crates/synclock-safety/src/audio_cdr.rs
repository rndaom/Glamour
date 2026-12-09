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
use synclock_vrf::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
use synclock_vrf::vrf::VrfResource;

#[derive(Debug, Clone)]
pub struct DecodedAudioStats {
    pub sample_rate: u32,
    pub channels: u32,
    pub duration_secs: f64,
    pub rms_dbfs: f64,
    pub pcm16_le: Vec<u8>,
}

/// Strictly decodes an untrusted raw MP3 stream in pure Rust (`verify = true`),
/// enforcing a hard decoded-sample cap so compressed silence bombs cannot OOM.
pub fn decode_and_verify_mp3(
    mp3_bytes: &[u8],
    max_duration_secs: f64,
) -> Result<DecodedAudioStats, String> {
    if mp3_bytes.len() < 4
        || mp3_bytes.starts_with(b"ID3")
        || mp3_bytes[0] != 0xFF
        || (mp3_bytes[1] & 0xE0) != 0xE0
    {
        return Err("MP3 missing raw frame sync header (0xFF 0xE0) or contains ID3 tag".into());
    }

    let cursor = Cursor::new(mp3_bytes.to_vec());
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
/// - Re-encodes decoded `MP3` bitstreams into clean canonical `PCM16` whenever the
///   reconstructed PCM16 fits within `max_slot_bytes` (downmixing stereo -> mono if needed),
///   preventing untrusted MP3 bitstreams from ever reaching Deadlock's C++ MP3 decoder.
pub fn disarm_vsnd_bytes(raw_vsnd: &[u8], max_slot_bytes: usize, max_duration_secs: f64) -> Result<Vec<u8>, String> {
    let mut vrf = VrfResource::parse(raw_vsnd).map_err(|e| e.to_string())?;
    vrf.blocks
        .retain(|b| matches!(&b.tag, b"CTRL" | b"DATA" | b"RED2" | b"RERL"));

    let ctrl_idx = vrf
        .blocks
        .iter()
        .position(|b| &b.tag == b"CTRL")
        .ok_or_else(|| "vsnd_c missing CTRL block".to_string())?;

    let mut doc = Kv3Document::parse(&vrf.blocks[ctrl_idx].data).map_err(|e| e.to_string())?;
    let fmt = doc
        .root
        .get("m_vSound")
        .and_then(|v| v.get("m_nFormat"))
        .and_then(Kv3Node::as_str)
        .unwrap_or("")
        .to_string();

    if fmt == "PCM16" {
        return vrf.serialize().map_err(|e| e.to_string());
    }

    if fmt == "MP3" {
        let decoded = decode_and_verify_mp3(&vrf.trailing_data, max_duration_secs)?;
        // Choose stereo PCM16 if it fits comfortably; otherwise downmix to mono PCM16.
        let header_overhead = 2048usize;
        let max_pcm = max_slot_bytes.saturating_sub(header_overhead);

        let (final_pcm, final_ch) = if decoded.pcm16_le.len() <= max_pcm {
            (decoded.pcm16_le, decoded.channels)
        } else if decoded.channels == 2 && (decoded.pcm16_le.len() / 2) <= max_pcm {
            let mut mono = Vec::with_capacity(decoded.pcm16_le.len() / 2);
            let (frames, _) = decoded.pcm16_le.as_chunks::<4>();
            for frame in frames {
                let l = i16::from_le_bytes([frame[0], frame[1]]) as i32;
                let r = i16::from_le_bytes([frame[2], frame[3]]) as i32;
                let avg = ((l + r) / 2) as i16;
                mono.extend_from_slice(&avg.to_le_bytes());
            }
            (mono, 1u32)
        } else {
            // Decoded cleanly with Symphonia verify=true, but PCM16 would exceed fixed slot size;
            // keep the strictly verified MP3 payload with stripped VRF blocks.
            return vrf.serialize().map_err(|e| e.to_string());
        };

        let sample_count = (final_pcm.len() / (2 * final_ch as usize)) as u32;
        if let Some(vs) = doc.root.get_mut("m_vSound") {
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
                    value: Kv3Value::UInt32(final_ch),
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
                    value: Kv3Value::UInt32(final_pcm.len() as u32),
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
        // Only rewrite if CTRL has no binary blobs (standard CVoiceContainerDefault has count_blobs = 0/1).
        if let Ok(rebuilt_ctrl) = doc.serialize(false) {
            vrf.blocks[ctrl_idx].data = rebuilt_ctrl;
            vrf.trailing_data = final_pcm;
        }
        return vrf.serialize().map_err(|e| e.to_string());
    }

    Err(format!("unsupported vsnd_c format '{fmt}'"))
}
