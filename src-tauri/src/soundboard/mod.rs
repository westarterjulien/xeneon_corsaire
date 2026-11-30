//! Soundboard : des sons joués dans les appels (Teams, Meet, WhatsApp, Discord…).
//!
//! Les applis d'appel n'écoutent qu'un micro. Edge Studio mélange le vrai micro et les sons, puis
//! écrit le tout dans « CABLE Input » (VB-CABLE) ; les applis écoutent « CABLE Output ».
//! Option (par défaut) : « CABLE Output » devient le micro par défaut de Windows tant qu'Edge Studio
//! tourne ; le vrai micro choisi dans Windows est suivi, et rétabli en quittant.

mod decode;
pub mod devices;
#[cfg(windows)]
mod engine;
pub mod mix;

use mix::Voice;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, Manager};

#[derive(Deserialize, Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub enabled: bool,
    /// Micros par ordre de préférence (identifiants Windows) : le premier branché est utilisé.
    pub mics: Vec<String>,
    /// Sortie du retour (None : sortie par défaut de Windows).
    pub monitor: Option<String>,
    /// Volume des sons dans le casque, 0 à 1.
    pub monitor_volume: f32,
    /// Volume des sons envoyés dans l'appel, 0 à 1.
    pub call_volume: f32,
    /// « CABLE Output » devient le micro par défaut de Windows tant qu'Edge Studio tourne.
    pub switch_default: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { enabled: false, mics: Vec::new(), monitor: None, monitor_volume: 0.6, call_volume: 0.8, switch_default: true }
    }
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Playing {
    pub id: String,
    pub pos: f64,
    pub len: f64,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// Moteur actif (soundboard activée et flux ouverts).
    pub running: bool,
    /// VB-CABLE installé.
    pub cable: bool,
    pub mic: Option<String>,
    pub mic_id: Option<String>,
    pub monitor: Option<String>,
    /// « CABLE Output » est actuellement le micro par défaut (mis par nous).
    pub default_switched: bool,
    pub error: Option<String>,
    pub playing: Vec<Playing>,
}

/// État partagé entre les commandes et le fil audio.
pub(crate) struct Shared {
    pub settings: Settings,
    /// Incrémenté à chaque changement de réglages : le moteur rouvre ses flux.
    pub generation: u64,
    pub voices: Vec<Voice>,
    pub status: Status,
}

pub(crate) static SHARED: Mutex<Shared> = Mutex::new(Shared {
    settings: Settings { enabled: false, mics: Vec::new(), monitor: None, monitor_volume: 0.6, call_volume: 0.8, switch_default: true },
    generation: 0,
    voices: Vec::new(),
    status: Status { running: false, cable: false, mic: None, mic_id: None, monitor: None, default_switched: false, error: None, playing: Vec::new() },
});

static APP: OnceLock<AppHandle> = OnceLock::new();

fn lock() -> std::sync::MutexGuard<'static, Shared> {
    SHARED.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------- Micro par défaut : mémorisé sur disque pour le rétablir même après un plantage ----------

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Persisted {
    /// Vrai micro par défaut avant notre bascule vers « CABLE Output ».
    pub previous_default: Option<String>,
    /// Nous avons mis « CABLE Output » par défaut.
    pub switched: bool,
}

fn state_path() -> Option<PathBuf> {
    APP.get()?.path().app_config_dir().ok().map(|d| d.join("soundboard-state.json"))
}

pub(crate) fn load_persisted() -> Persisted {
    state_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub(crate) fn save_persisted(p: &Persisted) {
    if let (Some(path), Ok(json)) = (state_path(), serde_json::to_string(p)) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, json);
    }
}

/// L'utilisateur a choisi un autre micro dans Windows : l'interface le met en tête des préférences.
pub(crate) fn emit_mic_chosen(id: &str) {
    use tauri::Emitter;
    if let Some(app) = APP.get() {
        let _ = app.emit("soundboard-mic", id.to_string());
    }
}

// ---------- Démarrage / arrêt ----------

pub fn start(app: &AppHandle) {
    let _ = APP.set(app.clone());
    // Réglages enregistrés (config.json → soundboard), avant même l'ouverture de l'interface.
    if let Some(s) = crate::config::read(app).and_then(|c| c.get("soundboard").cloned()).and_then(|v| serde_json::from_value::<Settings>(v).ok()) {
        let mut g = lock();
        g.settings = s;
        g.generation += 1;
    }
    #[cfg(windows)]
    engine::start();
}

/// En quittant : le vrai micro redevient le micro par défaut.
pub fn shutdown() {
    #[cfg(windows)]
    engine::restore_default();
}

// ---------- Bibliothèque de sons (dossier de l'appli, géré pour l'utilisateur) ----------

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SoundFile {
    pub id: String,
    pub name: String,
    /// Nom du fichier dans le dossier des sons.
    pub file: String,
    /// Durée en secondes (0 si inconnue).
    pub duration: f64,
}

fn sounds_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?.join("sounds");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// Fichier du dossier des sons, sans possibilité d'en sortir.
pub fn safe_name(file: &str) -> Option<&str> {
    let ok = !file.is_empty() && !file.contains(['/', '\\', ':']) && file != "." && file != "..";
    ok.then_some(file)
}

fn sound_path(app: &AppHandle, file: &str) -> Result<PathBuf, String> {
    let f = safe_name(file).ok_or("nom de fichier invalide")?;
    Ok(sounds_dir(app)?.join(f))
}

fn new_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{:x}", t ^ ((std::process::id() as u128) << 64))
}

const EXTENSIONS: [&str; 5] = ["mp3", "wav", "ogg", "flac", "oga"];

/// Ouvre l'explorateur, copie les sons choisis dans le dossier de l'appli et les décode pour vérifier qu'ils sont lisibles.
#[tauri::command]
pub async fn sounds_add(app: AppHandle) -> Result<Vec<SoundFile>, String> {
    use tauri_plugin_dialog::DialogExt;
    tauri::async_runtime::spawn_blocking(move || {
        // Fenêtre de choix bloquante : sur un fil à part, pas sur ceux des autres commandes.
        let mut dialog = app.dialog().file().set_title("Ajouter des sons").add_filter("Sons", &EXTENSIONS);
        // Au-dessus du Studio (sinon la fenêtre peut s'ouvrir derrière).
        if let Some(studio) = app.get_webview_window(crate::studio::LABEL) {
            dialog = dialog.set_parent(&studio);
        }
        let picked = dialog.blocking_pick_files();
        let Some(paths) = picked else { return Ok(Vec::new()) };
        let dir = sounds_dir(&app)?;
        let mut out = Vec::new();
        let mut errors = Vec::new();
        for p in paths {
            let Ok(src) = p.into_path() else { continue };
            let name = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "Son".into());
            let ext = src.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            let id = new_id();
            let file = format!("{id}.{ext}");
            let dest = dir.join(&file);
            if let Err(e) = std::fs::copy(&src, &dest) {
                errors.push(format!("{name} : {e}"));
                continue;
            }
            match decode::load(&dest) {
                Ok(s) => out.push(SoundFile { id, name, file, duration: s.len() as f64 / (mix::RATE as f64 * mix::CHANNELS as f64) }),
                Err(e) => {
                    let _ = std::fs::remove_file(&dest);
                    errors.push(format!("{name} : {e}"));
                }
            }
        }
        if out.is_empty() && !errors.is_empty() {
            return Err(errors.join(" ; "));
        }
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Supprime le fichier du dossier de l'appli (et arrête le son s'il joue).
#[tauri::command]
pub fn sounds_remove(app: AppHandle, id: String, file: String) -> Result<(), String> {
    lock().voices.retain(|v| v.id != id);
    let path = sound_path(&app, &file)?;
    decode::forget(&path);
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

// ---------- Lecture ----------

/// Lance le son, ou l'arrête s'il joue déjà. Renvoie vrai s'il joue désormais.
/// `start` / `end` : passage à jouer en secondes (end = 0 : jusqu'à la fin). `to_call` : faux pour l'écoute seule.
#[tauri::command]
pub async fn sb_play(app: AppHandle, id: String, file: String, volume: f32, start: f64, end: f64, to_call: bool) -> Result<bool, String> {
    {
        let mut g = lock();
        if g.voices.iter().any(|v| v.id == id) {
            g.voices.retain(|v| v.id != id);
            return Ok(false);
        }
        if !g.status.running {
            return Err(if g.settings.enabled { g.status.error.clone().unwrap_or_else(|| "soundboard en cours de démarrage".into()) } else { "soundboard désactivée (Studio → Soundboard)".into() });
        }
    }
    let path = sound_path(&app, &file)?;
    let samples = tauri::async_runtime::spawn_blocking(move || decode::load(&path)).await.map_err(|e| e.to_string())??;
    let mut g = lock();
    g.voices.retain(|v| v.id != id);
    g.voices.push(Voice::new(id, samples, start, end, volume, to_call));
    Ok(true)
}

#[tauri::command]
pub fn sb_stop_all() {
    lock().voices.clear();
}

#[tauri::command]
pub fn sb_status() -> Status {
    let g = lock();
    let mut s = g.status.clone();
    s.playing = g.voices.iter().map(|v| {
        let (pos, len) = v.progress();
        Playing { id: v.id.clone(), pos, len }
    }).collect();
    s
}

#[tauri::command]
pub fn sb_configure(settings: Settings) {
    let mut g = lock();
    g.settings = settings;
    g.generation += 1;
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceList {
    pub inputs: Vec<devices::Device>,
    pub outputs: Vec<devices::Device>,
    /// Vrai micro par défaut avant la bascule vers « CABLE Output ».
    pub previous_default: Option<String>,
}

#[tauri::command]
pub async fn sb_devices() -> Result<DeviceList, String> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(|| {
            engine::com();
            DeviceList { inputs: devices::list(devices::CAPTURE), outputs: devices::list(devices::RENDER), previous_default: load_persisted().previous_default }
        })
        .await
        .map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    Ok(DeviceList { inputs: Vec::new(), outputs: Vec::new(), previous_default: None })
}

#[cfg(test)]
mod tests {
    use super::safe_name;

    #[test]
    fn sound_names_stay_in_folder() {
        assert_eq!(safe_name("a1b2.mp3"), Some("a1b2.mp3"));
        assert_eq!(safe_name("../config.json"), None);
        assert_eq!(safe_name("C:\\Windows\\x.wav"), None);
        assert_eq!(safe_name(".."), None);
        assert_eq!(safe_name(""), None);
    }
}
