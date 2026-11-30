//! Fil audio de la soundboard (WASAPI, mode partagé, 48 kHz stéréo f32 converti par Windows).
//!
//! Chaque tour (≈ 3 ms) : lecture du micro → tampon ; écriture vers « CABLE Input » (micro + sons,
//! limiteur) ; écriture du retour casque (sons seuls). Toutes les 2 s : micro préféré branché ?
//! micro par défaut de Windows changé par l'utilisateur ? VB-CABLE présent ?

use super::devices::{self, CAPTURE, RENDER};
use super::mix::{mix_voices, Limiter, Ring, CHANNELS, RATE};
use super::{emit_mic_chosen, load_persisted, lock, save_persisted, Settings};
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::{
    IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDevice, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

/// Données gardées en avance dans les sorties : faible latence, sans trous si le fil prend un peu de retard.
const TARGET_FRAMES: u32 = RATE * 30 / 1000;
/// En dessous, la sortie va manquer de données : on complète par du silence.
const LOW_FRAMES: u32 = RATE * 6 / 1000;

pub fn com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * CHANNELS as u32 * 4,
        nBlockAlign: (CHANNELS * 4) as u16,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

fn client(dev: &IMMDevice, capture: bool) -> Result<IAudioClient, String> {
    unsafe {
        let c: IAudioClient = dev.Activate(CLSCTX_ALL, None).map_err(err)?;
        let fmt = format();
        // Windows convertit vers / depuis le format de l'appareil (fréquence, nombre de canaux).
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        let buffer = if capture { 1_000_000 } else { 500_000 }; // 100 ms / 50 ms, en unités de 100 ns
        c.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, buffer, 0, &fmt, None).map_err(err)?;
        Ok(c)
    }
}

struct Output {
    client: IAudioClient,
    render: IAudioRenderClient,
    size: u32,
}

impl Output {
    fn open(dev: &IMMDevice) -> Result<Output, String> {
        unsafe {
            let client = client(dev, false)?;
            let size = client.GetBufferSize().map_err(err)?;
            let render: IAudioRenderClient = client.GetService().map_err(err)?;
            client.Start().map_err(err)?;
            Ok(Output { client, render, size })
        }
    }

    fn padding(&self) -> windows::core::Result<u32> {
        unsafe { self.client.GetCurrentPadding() }
    }

    fn write(&self, data: &[f32]) -> windows::core::Result<()> {
        let frames = (data.len() / CHANNELS) as u32;
        if frames == 0 {
            return Ok(());
        }
        unsafe {
            let p = self.render.GetBuffer(frames)? as *mut f32;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            self.render.ReleaseBuffer(frames, 0)
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

struct Input {
    client: IAudioClient,
    capture: IAudioCaptureClient,
}

impl Input {
    fn open(dev: &IMMDevice) -> Result<Input, String> {
        unsafe {
            let client = client(dev, true)?;
            let capture: IAudioCaptureClient = client.GetService().map_err(err)?;
            client.Start().map_err(err)?;
            Ok(Input { client, capture })
        }
    }

    /// Lit tout ce que le micro a produit.
    fn read_into(&self, ring: &mut Ring) -> windows::core::Result<()> {
        unsafe {
            loop {
                if self.capture.GetNextPacketSize()? == 0 {
                    return Ok(());
                }
                let (mut p, mut frames, mut flags) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
                self.capture.GetBuffer(&mut p, &mut frames, &mut flags, None, None)?;
                let n = frames as usize * CHANNELS;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || p.is_null() {
                    ring.push(&vec![0.0; n]);
                } else {
                    ring.push(std::slice::from_raw_parts(p as *const f32, n));
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// Flux ouverts pour une configuration donnée.
struct Streams {
    mic: Option<Input>,
    mic_id: Option<String>,
    cable: Option<Output>,
    monitor: Option<Output>,
    mic_ring: Ring,
    mon_ring: Ring,
    limiter: Limiter,
    call: Vec<f32>,
    mon: Vec<f32>,
}

impl Streams {
    fn open(settings: &Settings, mic_id: Option<String>, cable_id: Option<&str>) -> Result<(Streams, Option<String>, Option<String>), String> {
        let cable = match cable_id {
            Some(id) => Some(Output::open(&devices::open(id)?)?),
            None => None,
        };
        let mon_dev = match &settings.monitor {
            Some(id) => devices::open(id).or_else(|_| devices::open_default(RENDER)),
            None => devices::open_default(RENDER),
        }?;
        let monitor = Output::open(&mon_dev).ok();
        let monitor_name = devices::list(RENDER).into_iter().find(|d| Some(&d.id) == mon_id(&mon_dev).as_ref()).map(|d| d.name);
        // Le micro n'a de sens qu'avec VB-CABLE (sinon personne ne l'entendrait).
        let (mic, mic_name) = match (&mic_id, cable.is_some()) {
            (Some(id), true) => {
                let name = devices::list(CAPTURE).into_iter().find(|d| &d.id == id).map(|d| d.name);
                (Some(Input::open(&devices::open(id)?)?), name)
            }
            _ => (None, None),
        };
        if cable.is_none() && monitor.is_none() {
            return Err("aucune sortie audio disponible".into());
        }
        let s = Streams {
            mic,
            mic_id,
            cable,
            monitor,
            mic_ring: Ring::new((RATE / 1000 * 80) as usize),
            mon_ring: Ring::new((RATE / 1000 * 120) as usize),
            limiter: Limiter::default(),
            call: vec![0.0; 8192 * CHANNELS],
            mon: vec![0.0; 8192 * CHANNELS],
        };
        Ok((s, mic_name, monitor_name))
    }

    /// Un tour de mélange. Erreur : appareil débranché ou invalidé, les flux sont à rouvrir.
    fn cycle(&mut self, settings: &Settings) -> windows::core::Result<()> {
        if let Some(m) = &self.mic {
            m.read_into(&mut self.mic_ring)?;
        }
        if let Some(cable) = &self.cable {
            let padding = cable.padding()?;
            let space = TARGET_FRAMES.saturating_sub(padding).min(cable.size - padding.min(cable.size)) as usize;
            // Rythme dicté par le micro (pas de trous dans la voix) ; silence seulement si la sortie va manquer.
            let mut n = if self.mic.is_some() { space.min(self.mic_ring.frames()) } else { space };
            if padding < LOW_FRAMES {
                n = space;
            }
            let n = n.min(self.call.len() / CHANNELS);
            if n > 0 {
                let len = n * CHANNELS;
                {
                    let mut g = lock();
                    mix_voices(&mut g.voices, n, &mut self.call, &mut self.mon);
                }
                for s in &mut self.call[..len] {
                    *s *= settings.call_volume;
                }
                self.mic_ring.add_into(&mut self.call[..len], 1.0);
                self.limiter.process(&mut self.call[..len]);
                cable.write(&self.call[..len])?;
                for s in &mut self.mon[..len] {
                    *s *= settings.monitor_volume;
                }
                self.mon_ring.push(&self.mon[..len]);
            }
        }
        if let Some(monitor) = &self.monitor {
            let padding = monitor.padding()?;
            let space = (TARGET_FRAMES.saturating_sub(padding) as usize).min(self.mon.len() / CHANNELS);
            if space > 0 {
                let len = space * CHANNELS;
                if self.cable.is_some() {
                    // Le câble mène la danse : le casque rejoue ce qui a été mélangé.
                    let n = if padding < LOW_FRAMES { space } else { space.min(self.mon_ring.frames()) };
                    if n > 0 {
                        self.mon[..n * CHANNELS].fill(0.0);
                        self.mon_ring.add_into(&mut self.mon[..n * CHANNELS], 1.0);
                        monitor.write(&self.mon[..n * CHANNELS])?;
                    }
                } else {
                    // Sans VB-CABLE : les sons ne sont joués que dans le casque.
                    {
                        let mut g = lock();
                        mix_voices(&mut g.voices, space, &mut self.call, &mut self.mon);
                    }
                    for s in &mut self.mon[..len] {
                        *s *= settings.monitor_volume;
                    }
                    self.limiter.process(&mut self.mon[..len]);
                    monitor.write(&self.mon[..len])?;
                }
            }
        }
        Ok(())
    }
}

fn mon_id(d: &IMMDevice) -> Option<String> {
    unsafe {
        let p = d.GetId().ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const std::ffi::c_void));
        s
    }
}

/// Micro à utiliser : le premier préféré branché, sinon l'ancien micro par défaut, sinon le premier trouvé.
pub fn pick_mic(prefs: &[String], available: &[devices::Device], previous: Option<&str>) -> Option<String> {
    let real: Vec<&devices::Device> = available.iter().filter(|d| !d.is_cable).collect();
    prefs
        .iter()
        .find(|p| real.iter().any(|d| &d.id == *p))
        .cloned()
        .or_else(|| previous.filter(|p| real.iter().any(|d| d.id == *p)).map(str::to_owned))
        .or_else(|| real.iter().find(|d| d.is_default).map(|d| d.id.clone()))
        .or_else(|| real.first().map(|d| d.id.clone()))
}

/// Rétablit le vrai micro par défaut si nous l'avions remplacé par « CABLE Output ».
pub fn restore_default() {
    com();
    let mut p = load_persisted();
    if !p.switched {
        return;
    }
    if let Some(prev) = &p.previous_default {
        if devices::list(CAPTURE).iter().any(|d| &d.id == prev) {
            if let Err(e) = devices::set_default(prev) {
                eprintln!("[soundboard] rétablissement du micro : {e}");
            }
        }
    }
    p.switched = false;
    save_persisted(&p);
    lock().status.default_switched = false;
}

/// Micro par défaut de Windows : « CABLE Output » tant que la soundboard tourne ; un autre micro choisi
/// dans Windows devient le micro utilisé (et « CABLE Output » est remis par défaut).
fn manage_default(settings: &Settings, cable_capture: Option<&devices::Device>) {
    let mut p = load_persisted();
    let Some(cable) = cable_capture.filter(|_| settings.switch_default) else {
        if p.switched {
            restore_default();
        }
        return;
    };
    let current = devices::default_id(CAPTURE);
    if current.as_deref() == Some(cable.id.as_str()) {
        if !p.switched {
            p.switched = true;
            save_persisted(&p);
        }
        lock().status.default_switched = true;
        return;
    }
    if let Some(cur) = current {
        // Déjà basculé auparavant : c'est l'utilisateur qui vient de choisir ce micro dans Windows.
        if p.switched {
            emit_mic_chosen(&cur);
            let mut g = lock();
            g.settings.mics.retain(|m| m != &cur);
            g.settings.mics.insert(0, cur.clone());
        }
        p.previous_default = Some(cur);
    }
    match devices::set_default(&cable.id) {
        Ok(()) => {
            p.switched = true;
            lock().status.default_switched = true;
        }
        Err(e) => lock().status.error = Some(format!("micro par défaut non modifié : {e}")),
    }
    save_persisted(&p);
}

pub fn start() {
    std::thread::Builder::new()
        .name("soundboard".into())
        .spawn(run)
        .map(|_| ())
        .unwrap_or_else(|e| eprintln!("[soundboard] {e}"));
}

fn run() {
    com();
    unsafe {
        // Minuterie à 1 ms : les tours de 3 ms sont tenus.
        windows::Win32::Media::timeBeginPeriod(1);
    }
    let mut streams: Option<Streams> = None;
    let mut opened_gen = u64::MAX;
    let mut retry_at = Instant::now();
    let mut housekeeping_at = Instant::now();
    let mut wanted_mic: Option<String> = None;
    let mut cable_ids: (Option<String>, Option<String>) = (None, None);

    loop {
        let (settings, generation) = {
            let g = lock();
            (g.settings.clone(), g.generation)
        };

        if !settings.enabled {
            if streams.take().is_some() || lock().status.running {
                let mut g = lock();
                g.status.running = false;
                g.voices.clear();
            }
            if load_persisted().switched {
                restore_default();
            }
            opened_gen = u64::MAX;
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }

        // Toutes les 2 s : VB-CABLE, micro par défaut, micro préféré.
        if Instant::now() >= housekeeping_at {
            housekeeping_at = Instant::now() + Duration::from_secs(2);
            let (render, capture) = devices::cable();
            lock().status.cable = render.is_some() && capture.is_some();
            manage_default(&settings, capture.as_ref());
            let prefs = lock().settings.mics.clone();
            let previous = load_persisted().previous_default;
            let mic = pick_mic(&prefs, &devices::list(CAPTURE), previous.as_deref());
            let ids = (render.map(|d| d.id), capture.map(|d| d.id));
            if mic != wanted_mic || ids != cable_ids {
                wanted_mic = mic;
                cable_ids = ids;
                streams = None; // rouvre avec le bon micro / la bonne sortie
            }
        }

        if streams.is_none() || opened_gen != generation {
            if Instant::now() < retry_at {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            streams = None;
            let cable_render = cable_ids.0.clone().filter(|_| cable_ids.1.is_some());
            match Streams::open(&settings, wanted_mic.clone(), cable_render.as_deref()) {
                Ok((s, mic_name, monitor_name)) => {
                    let mut g = lock();
                    g.status.running = true;
                    g.status.mic = mic_name;
                    g.status.mic_id = s.mic_id.clone().filter(|_| s.mic.is_some());
                    g.status.monitor = monitor_name;
                    g.status.error = if s.cable.is_none() { Some("VB-CABLE n'est pas installé : les sons ne sont joués que dans ton casque".into()) } else { None };
                    drop(g);
                    streams = Some(s);
                    opened_gen = generation;
                }
                Err(e) => {
                    let mut g = lock();
                    g.status.running = false;
                    g.status.error = Some(e);
                    retry_at = Instant::now() + Duration::from_secs(2);
                    continue;
                }
            }
        }

        if let Some(s) = streams.as_mut() {
            if let Err(e) = s.cycle(&settings) {
                // Casque ou micro débranché : on rouvre après une courte pause.
                streams = None;
                let msg = if e.code() == AUDCLNT_E_DEVICE_INVALIDATED { "périphérique audio débranché, reconnexion…".to_string() } else { e.message().to_string() };
                lock().status.error = Some(msg);
                retry_at = Instant::now() + Duration::from_millis(500);
                housekeeping_at = Instant::now();
            }
        }
        std::thread::sleep(Duration::from_millis(3));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, cable: bool, default: bool) -> devices::Device {
        devices::Device { id: id.into(), name: id.into(), is_cable: cable, is_default: default }
    }

    #[test]
    fn picks_preferred_mic_then_fallbacks() {
        let list = vec![dev("casque", false, false), dev("cable", true, true), dev("shure", false, false)];
        assert_eq!(pick_mic(&["shure".into(), "casque".into()], &list, None).as_deref(), Some("shure"));
        assert_eq!(pick_mic(&["absent".into(), "casque".into()], &list, None).as_deref(), Some("casque"));
        assert_eq!(pick_mic(&[], &list, Some("shure")).as_deref(), Some("shure"));
        // jamais le câble lui-même
        assert_eq!(pick_mic(&["cable".into()], &list, None).as_deref(), Some("casque"));
        assert_eq!(pick_mic(&[], &[dev("cable", true, true)], None), None);
    }
}
