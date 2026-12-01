//! Décodage des sons (MP3, WAV, OGG, FLAC) en 48 kHz stéréo f32, avec un cache en mémoire.

use super::mix::{CHANNELS, RATE};
use rubato::{FftFixedIn, Resampler};
use std::collections::VecDeque;
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// Au-delà, le son est tronqué (un son de soundboard est court ; évite de saturer la mémoire).
const MAX_SECONDS: usize = 10 * 60;
/// Taille maximale du cache (en échantillons f32 ; 64 M ≈ 256 Mo ≈ 11 min de son).
const CACHE_SAMPLES: usize = 64 * 1024 * 1024;

type Entry = (String, SystemTime, Arc<Vec<f32>>);
static CACHE: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

/// Son décodé, depuis le cache si le fichier n'a pas changé.
pub fn load(path: &Path) -> Result<Arc<Vec<f32>>, String> {
    let key = path.to_string_lossy().to_string();
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).map_err(|_| "fichier son introuvable".to_string())?;
    if let Ok(c) = CACHE.lock() {
        if let Some((_, _, s)) = c.iter().find(|(k, t, _)| *k == key && *t == mtime) {
            return Ok(s.clone());
        }
    }
    let samples = Arc::new(decode(path)?);
    if let Ok(mut c) = CACHE.lock() {
        c.retain(|(k, _, _)| *k != key);
        c.push_back((key, mtime, samples.clone()));
        while c.iter().map(|(_, _, s)| s.len()).sum::<usize>() > CACHE_SAMPLES && c.len() > 1 {
            c.pop_front();
        }
    }
    Ok(samples)
}

/// Oublie un son (fichier supprimé).
pub fn forget(path: &Path) {
    let key = path.to_string_lossy().to_string();
    if let Ok(mut c) = CACHE.lock() {
        c.retain(|(k, _, _)| *k != key);
    }
}

fn decode(path: &Path) -> Result<Vec<f32>, String> {
    let file = File::open(path).map_err(|e| format!("lecture impossible : {e}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|_| "format audio non reconnu (MP3, WAV, OGG ou FLAC attendu)".to_string())?;
    let mut format = probed.format;
    let track = format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL).ok_or("aucune piste audio")?;
    let track_id = track.id;
    let rate = track.codec_params.sample_rate.ok_or("fréquence d'échantillonnage inconnue")?;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|_| "codec non pris en charge".to_string())?;

    let limit = MAX_SECONDS * rate as usize * CHANNELS;
    let mut stereo: Vec<f32> = Vec::new();
    let mut buf: Option<SampleBuffer<f32>> = None;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(Error::ResetRequired) => break,
            Err(e) => return Err(format!("fichier abîmé : {e}")),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(Error::DecodeError(_)) => continue, // paquet abîmé : on passe
            Err(e) => return Err(format!("décodage impossible : {e}")),
        };
        let spec = *decoded.spec();
        let frames = decoded.capacity();
        if buf.as_ref().is_none_or(|b| b.capacity() < frames * spec.channels.count()) {
            buf = Some(SampleBuffer::<f32>::new(frames as u64, spec));
        }
        let Some(sb) = buf.as_mut() else { continue };
        sb.copy_interleaved_ref(decoded);
        to_stereo(sb.samples(), spec.channels.count(), &mut stereo);
        if stereo.len() >= limit {
            stereo.truncate(limit);
            break;
        }
    }
    if stereo.is_empty() {
        return Err("le fichier ne contient aucun son".into());
    }
    if rate == RATE {
        Ok(stereo)
    } else {
        resample(&stereo, rate)
    }
}

/// Entrelacé n canaux → stéréo (mono dupliqué, au-delà de 2 canaux : les deux premiers).
pub fn to_stereo(src: &[f32], channels: usize, out: &mut Vec<f32>) {
    match channels {
        0 => {}
        1 => {
            for s in src {
                out.push(*s);
                out.push(*s);
            }
        }
        n => {
            for f in src.chunks_exact(n) {
                out.push(f[0]);
                out.push(f[1]);
            }
        }
    }
}

/// Rééchantillonnage haute qualité (FFT) vers 48 kHz.
pub fn resample(stereo: &[f32], rate_in: u32) -> Result<Vec<f32>, String> {
    let chunk = 1024;
    let mut r = FftFixedIn::<f32>::new(rate_in as usize, RATE as usize, chunk, 2, CHANNELS).map_err(|e| e.to_string())?;
    let frames = stereo.len() / CHANNELS;
    let (mut left, mut right) = (Vec::with_capacity(frames), Vec::with_capacity(frames));
    for (i, s) in stereo.iter().enumerate() {
        if i % CHANNELS == 0 {
            left.push(*s);
        } else {
            right.push(*s);
        }
    }
    let expected = (frames as u64 * RATE as u64 / rate_in as u64) as usize;
    let delay = r.output_delay();
    let mut out = Vec::with_capacity((expected + delay + chunk * 2) * CHANNELS);
    fn push(out: &mut Vec<f32>, w: Vec<Vec<f32>>) {
        for (l, r) in w[0].iter().zip(&w[1]) {
            out.push(*l);
            out.push(*r);
        }
    }
    let mut pos = 0;
    while pos + chunk <= frames {
        push(&mut out, r.process(&[&left[pos..pos + chunk], &right[pos..pos + chunk]], None).map_err(|e| e.to_string())?);
        pos += chunk;
    }
    if pos < frames {
        push(&mut out, r.process_partial(Some(&[&left[pos..], &right[pos..]]), None).map_err(|e| e.to_string())?);
    }
    // Vide le tampon interne du rééchantillonneur jusqu'à obtenir toute la fin du son.
    while out.len() / CHANNELS < expected + delay {
        let w = r.process_partial::<&[f32]>(None, None).map_err(|e| e.to_string())?;
        if w[0].is_empty() {
            break;
        }
        push(&mut out, w);
    }
    let start = (delay * CHANNELS).min(out.len());
    let end = ((delay + expected) * CHANNELS).min(out.len());
    Ok(out[start..end].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mono_and_multichannel_to_stereo() {
        let mut out = Vec::new();
        to_stereo(&[0.1, 0.2], 1, &mut out);
        assert_eq!(out, vec![0.1, 0.1, 0.2, 0.2]);
        out.clear();
        to_stereo(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 3, &mut out);
        assert_eq!(out, vec![1.0, 2.0, 4.0, 5.0]);
    }

    #[test]
    fn resample_keeps_duration_and_pitch() {
        // 1 s de La 440 Hz à 44,1 kHz → 1 s à 48 kHz, même fréquence.
        let rate = 44_100u32;
        let mut s = Vec::new();
        for i in 0..rate as usize {
            let v = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin() * 0.5;
            s.push(v);
            s.push(v);
        }
        let out = resample(&s, rate).unwrap();
        assert_eq!(out.len() / CHANNELS, RATE as usize);
        // Passages par zéro montants ≈ 440 sur une seconde.
        let left: Vec<f32> = out.iter().step_by(2).copied().collect();
        let crossings = left.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        assert!((438..=442).contains(&crossings), "{crossings}");
        let peak = left[1000..47000].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!((0.45..0.55).contains(&peak), "{peak}");
    }
}
