//! Fil audio de la soundboard (WASAPI, mode partagé, 48 kHz stéréo f32 converti par Windows).
//!
//! Chaque tour (≈ 3 ms) : lecture du micro → tampon ; écriture vers « CABLE Input » (micro + sons,
//! limiteur) ; écriture du retour casque (sons seuls). Toutes les 2 s : micro préféré branché ?
//! micro par défaut de Windows changé par l'utilisateur ? VB-CABLE présent ?

use super::defaults::Persisted;
use super::devices::{self, Device, CAPTURE, RENDER};
use super::mix::{finish_call, mix_voices, output_space, Limiter, Ring, CHANNELS, RATE};
use super::{emit_mic_chosen, load_persisted, lock, save_persisted, Settings, Status};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::{
    IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDevice, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};

/// Données gardées en avance dans les sorties : faible latence, sans trous si le fil prend un peu de retard.
const TARGET_FRAMES: u32 = RATE * 30 / 1000;
/// En dessous, la sortie va manquer de données : on complète par du silence.
const LOW_FRAMES: u32 = RATE * 6 / 1000;

pub struct ComApartment(bool);

pub fn com() -> ComApartment {
    ComApartment(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() })
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 { unsafe { CoUninitialize() } }
    }
}

fn format(channels: u16) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: channels,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * u32::from(channels) * 4,
        nBlockAlign: channels * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

fn err(e: windows::core::Error) -> String {
    format!("{} (0x{:08X})", e.message(), e.code().0 as u32)
}

fn client(dev: &IMMDevice, capture: bool, channels: u16) -> Result<IAudioClient, String> {
    unsafe {
        let c: IAudioClient = dev.Activate(CLSCTX_ALL, None).map_err(err)?;
        let fmt = format(channels);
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
            let client = client(dev, false, CHANNELS as u16)?;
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
    channels: usize,
}

impl Input {
    fn open(dev: &IMMDevice) -> Result<Input, String> {
        unsafe {
            let (client, channels) = match client(dev, true, CHANNELS as u16) {
                Ok(c) => (c, CHANNELS),
                Err(_) => (client(dev, true, 1)?, 1),
            };
            let capture: IAudioCaptureClient = client.GetService().map_err(err)?;
            client.Start().map_err(err)?;
            Ok(Input { client, capture, channels })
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
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || p.is_null() {
                    ring.push_silence(frames as usize);
                } else {
                    let samples = std::slice::from_raw_parts(p as *const f32, frames as usize * self.channels);
                    if self.channels == 1 { ring.push_mono(samples) } else { ring.push(samples) }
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

/// Chaque périphérique se reconnecte indépendamment. La perte du casque ne coupe pas l'appel.
struct Endpoint<T> {
    device: Option<Device>,
    stream: Option<T>,
    error: Option<String>,
}

impl<T> Endpoint<T> {
    fn new() -> Self {
        Self { device: None, stream: None, error: None }
    }

    fn connect(&mut self, device: Option<&Device>, open: fn(&IMMDevice) -> Result<T, String>) -> bool {
        let same = self.device.as_ref().map(|d| &d.id) == device.map(|d| &d.id);
        if same && (self.stream.is_some() || device.is_none()) { return false; }
        self.stream = None;
        self.device = device.cloned();
        self.error = None;
        if let Some(d) = device {
            match devices::open(&d.id).and_then(|dev| open(&dev)) {
                Ok(stream) => self.stream = Some(stream),
                Err(e) => self.error = Some(format!("{} — {e}", d.name)),
            }
        }
        true
    }

    fn fail(&mut self, e: windows::core::Error) {
        self.stream = None;
        self.error = Some(format!("{} — {}", self.device.as_ref().map_or("Périphérique", |d| d.name.as_str()), err(e)));
    }

    fn active(&self) -> Option<&Device> {
        self.stream.as_ref().and(self.device.as_ref())
    }
}

struct Streams {
    mic: Endpoint<Input>,
    cable: Endpoint<Output>,
    monitor: Endpoint<Output>,
    mic_ring: Ring,
    mon_ring: Ring,
    limiter: Limiter,
    call: Vec<f32>,
    mon: Vec<f32>,
    wrote_call: bool,
    peak: f32,
    peak_at: Instant,
}

impl Streams {
    fn new() -> Self {
        Self {
            mic: Endpoint::new(), cable: Endpoint::new(), monitor: Endpoint::new(),
            mic_ring: Ring::new((RATE / 1000 * 80) as usize),
            mon_ring: Ring::new((RATE / 1000 * 120) as usize),
            limiter: Limiter::default(),
            call: vec![0.0; 8192 * CHANNELS], mon: vec![0.0; 8192 * CHANNELS],
            wrote_call: false, peak: 0.0, peak_at: Instant::now(),
        }
    }

    fn connect(&mut self, mic: Option<&Device>, cable: Option<&Device>, monitor: Option<&Device>) {
        if self.cable.connect(cable, Output::open) {
            self.wrote_call = false;
            self.peak = 0.0;
            self.limiter = Limiter::default();
            self.mic_ring.clear();
            self.mon_ring.clear();
        }
        if self.mic.connect(mic.filter(|_| self.cable.stream.is_some()), Input::open) {
            self.mic_ring.clear();
        }
        if self.monitor.connect(monitor, Output::open) { self.mon_ring.clear(); }
    }

    fn write_call(&mut self, settings: &Settings) -> windows::core::Result<()> {
        let Some(cable) = &self.cable.stream else { return Ok(()) };
        let padding = cable.padding()?;
        let space = output_space(cable.size, padding, TARGET_FRAMES).min(self.call.len() / CHANNELS);
        let n = if self.mic.stream.is_some() && padding >= LOW_FRAMES { space.min(self.mic_ring.frames()) } else { space };
        if n == 0 { return Ok(()) }
        let len = n * CHANNELS;
        mix_voices(&mut lock().voices, n, &mut self.call, &mut self.mon);
        let peak = finish_call(&mut self.call[..len], settings.call_volume, &mut self.mic_ring, &mut self.limiter);
        cable.write(&self.call[..len])?;
        self.wrote_call = true;
        if peak >= self.peak || self.peak_at.elapsed() >= Duration::from_millis(400) {
            self.peak = peak;
            self.peak_at = Instant::now();
        }
        if self.monitor.stream.is_some() {
            for s in &mut self.mon[..len] { *s *= settings.monitor_volume; }
            self.mon_ring.push(&self.mon[..len]);
        }
        Ok(())
    }

    fn write_monitor(&mut self, settings: &Settings) -> windows::core::Result<()> {
        let Some(monitor) = &self.monitor.stream else { return Ok(()) };
        let padding = monitor.padding()?;
        let space = output_space(monitor.size, padding, TARGET_FRAMES).min(self.mon.len() / CHANNELS);
        let n = if self.cable.stream.is_some() && padding >= LOW_FRAMES { space.min(self.mon_ring.frames()) } else { space };
        if n == 0 { return Ok(()) }
        let len = n * CHANNELS;
        if self.cable.stream.is_some() {
            self.mon[..len].fill(0.0);
            self.mon_ring.add_into(&mut self.mon[..len], 1.0);
        } else {
            mix_voices(&mut lock().voices, n, &mut self.call, &mut self.mon);
            for s in &mut self.mon[..len] { *s = (*s * settings.monitor_volume).clamp(-1.0, 1.0); }
        }
        monitor.write(&self.mon[..len])
    }

    /// Une première écriture ou la perte d'une route doit être publiée sans attendre le recensement suivant.
    fn cycle(&mut self, settings: &Settings) -> bool {
        let was_ready = self.wrote_call;
        let mut failed = false;
        if let Some(mic) = &self.mic.stream {
            if let Err(e) = mic.read_into(&mut self.mic_ring) {
                self.mic.fail(e);
                self.mic_ring.clear();
                failed = true;
            }
        }
        if let Err(e) = self.write_call(settings) {
            self.cable.fail(e);
            self.wrote_call = false;
            self.peak = 0.0;
            let mut g = lock();
            g.voices.retain(|v| !v.to_call);
            g.pending.retain(|_, (_, call)| !*call);
            failed = true;
        }
        if let Err(e) = self.write_monitor(settings) {
            self.monitor.fail(e);
            self.mon_ring.clear();
            failed = true;
        }
        failed || was_ready != self.wrote_call
    }
}

/// Conserve les trois réglages d'origine avant de toucher à Windows. Après une erreur
/// partielle, seuls les rôles encore attachés à notre câble seront restaurés.
fn manage_default(state: &mut Persisted, inputs: &[Device], target: Option<&Device>) -> Result<bool, String> {
    if target.is_none() && !state.switched { return Ok(false) }
    let current = devices::capture_defaults()?;
    let plan = state.plan(&current, inputs, target);
    if plan.state != *state {
        save_persisted(&plan.state).map_err(|e| format!("Sauvegarde des micros Windows impossible ({e})"))?;
        *state = plan.state;
    }
    let mut after = state.clone();
    let mut errors = Vec::new();
    for (role, id) in plan.writes.iter().enumerate() {
        let Some(id) = id else { continue };
        if let Err(e) = devices::set_default(role, id) {
            errors.push(format!("Micro Windows ({}) — {e}", ["général", "multimédia", "communications"][role]));
        }
    }
    let observed = if plan.writes.iter().any(Option::is_some) { devices::capture_defaults()? } else { current };
    for (role, id) in plan.writes.iter().enumerate() {
        let Some(id) = id else { continue };
        let applied = observed[role].as_ref() == Some(id);
        let still_physical = inputs.iter().any(|d| !d.is_cable && observed[role].as_ref() == Some(&d.id));
        if (target.is_none() && applied) || (target.is_some() && !applied && still_physical) {
            after.restored(role);
        }
    }
    if after != *state {
        save_persisted(&after)?;
        *state = after;
    }
    if let Some(id) = plan.chosen_mic {
        let mut g = lock();
        if g.settings.mics.first() != Some(&id) {
            g.settings.mics.retain(|m| m != &id);
            g.settings.mics.insert(0, id.clone());
            g.generation += 1;
            drop(g);
            emit_mic_chosen(&id);
        }
    }
    if !errors.is_empty() { return Err(errors.join(" · ")) }
    if target.is_none() && state.switched {
        return Err("Restauration du micro en attente. Rebranche un micro physique dans Windows.".into());
    }
    let all_selected = target.is_some_and(|t| observed.iter().all(|id| id.as_ref() == Some(&t.id)));
    if target.is_some() && !all_selected {
        return Err("Le micro par défaut n’est pas confirmé pour tous les rôles Windows. Sélectionne l’entrée du câble dans Discord.".into());
    }
    Ok(all_selected)
}

static STOPPING: AtomicBool = AtomicBool::new(false);
static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

pub fn start() {
    match std::thread::Builder::new().name("soundboard".into()).spawn(run) {
        Ok(handle) => *THREAD.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle),
        Err(e) => lock().status.error = Some(format!("Démarrage du moteur audio impossible ({e})")),
    }
}

pub fn shutdown() {
    STOPPING.store(true, Ordering::Release);
    if let Some(handle) = THREAD.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = handle.join();
    }
}

fn run() {
    let _apartment = com();
    unsafe { windows::Win32::Media::timeBeginPeriod(1); }
    let mut streams = Streams::new();
    let mut state = load_persisted();
    let mut generation = u64::MAX;
    let mut scan_at = Instant::now();
    let mut enabled = false;
    let mut inputs = Vec::new();
    let mut capture = None;
    let mut cable_detected = false;

    while !STOPPING.load(Ordering::Acquire) {
        let (settings, revision) = { let g = lock(); (g.settings.clone(), g.generation) };
        if !settings.enabled {
            if enabled {
                streams = Streams::new();
                let mut g = lock();
                g.status = Status::default();
                g.voices.clear();
                g.pending.clear();
                scan_at = Instant::now();
                enabled = false;
            }
            if state.switched && Instant::now() >= scan_at {
                let restored = manage_default(&mut state, &devices::list(CAPTURE), None);
                lock().status.error = restored.err();
                scan_at = Instant::now() + Duration::from_secs(2);
            }
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }

        let scan = !enabled || revision != generation || Instant::now() >= scan_at;
        enabled = true;
        if scan {
            generation = revision;
            scan_at = Instant::now() + Duration::from_secs(2);
            inputs = devices::list(CAPTURE);
            let outputs = devices::list(RENDER);
            capture = devices::cable_endpoint(&inputs, "CABLE Output").cloned();
            let render = devices::cable_endpoint(&outputs, "CABLE Input").filter(|_| capture.is_some());
            cable_detected = render.is_some();
            let mic = devices::pick_mic(&settings.mics, &inputs, state.previous_default.as_deref());
            streams.connect(mic, render, devices::monitor(&outputs, settings.monitor.as_deref()));
        }
        let changed = streams.cycle(&settings);
        if scan || changed {
            // Le défaut Windows ne change qu'une fois le micro ouvert et le mélange écrit avec succès.
            let auto = capture.as_ref().filter(|_| settings.switch_default && streams.wrote_call && streams.mic.active().is_some());
            let switched = manage_default(&mut state, &inputs, auto);
            let mut messages: Vec<String> = Vec::new();
            if !cable_detected { messages.push("Windows doit présenter les deux extrémités de VB-CABLE pour envoyer du son dans un appel.".into()); }
            if let Some(e) = &streams.cable.error { messages.push(format!("Sortie vers VB-CABLE indisponible. {e}")); }
            if let Some(e) = &streams.mic.error { messages.push(format!("Capture du micro indisponible. {e}")); }
            else if streams.wrote_call && streams.mic.active().is_none() {
                messages.push("Aucun micro physique ouvert. Le câble transporte uniquement les sons du Deck.".into());
            }
            if let Some(e) = &streams.monitor.error { messages.push(format!("Retour casque indisponible. {e}")); }
            if let Err(e) = &switched { messages.push(e.clone()); }
            let mut g = lock();
            g.status.running = streams.wrote_call || streams.monitor.active().is_some();
            g.status.cable = cable_detected;
            g.status.call_device = capture.as_ref().filter(|_| streams.wrote_call).map(|d| d.name.clone());
            g.status.mic = streams.mic.active().map(|d| d.name.clone());
            g.status.mic_id = streams.mic.active().map(|d| d.id.clone());
            g.status.monitor = streams.monitor.active().map(|d| d.name.clone());
            g.status.default_switched = switched.unwrap_or(false);
            g.status.error = (!messages.is_empty()).then(|| messages.join(" "));
            if !streams.wrote_call {
                g.voices.retain(|v| !v.to_call);
                g.pending.retain(|_, (_, call)| !*call);
            }
        }
        lock().status.call_peak = if streams.peak_at.elapsed() < Duration::from_millis(500) { streams.peak } else { 0.0 };
        std::thread::sleep(Duration::from_millis(3));
    }
    drop(streams);
    if let Err(e) = manage_default(&mut state, &devices::list(CAPTURE), None) { eprintln!("[soundboard] {e}"); }
    unsafe { windows::Win32::Media::timeEndPeriod(1); }
}
