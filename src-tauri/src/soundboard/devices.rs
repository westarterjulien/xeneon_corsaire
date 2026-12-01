//! Périphériques audio : liste des micros et sorties, repérage de VB-CABLE,
//! micro par défaut de Windows (lecture et changement).

use serde::Serialize;

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Fait partie de VB-CABLE (« CABLE Input » / « CABLE Output »).
    pub is_cable: bool,
    pub is_default: bool,
}

/// VB-CABLE : « CABLE Input (VB-Audio Virtual Cable) » en sortie, « CABLE Output (…) » en entrée.
pub fn is_cable_name(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("vb-audio virtual cable") || n.starts_with("cable input") || n.starts_with("cable output")
}

pub fn cable_endpoint<'a>(devices: &'a [Device], primary: &str) -> Option<&'a Device> {
    let candidates = || devices.iter().filter(|d| d.is_cable);
    candidates().find(|d| d.name.split('(').next().unwrap_or("").trim().eq_ignore_ascii_case(primary))
        .or_else(|| {
            // Le nom standard peut avoir été personnalisé à côté de « CABLE In 16ch ».
            let mut stereo = candidates().filter(|d| !d.name.to_ascii_lowercase().contains("16ch"));
            if let Some(first) = stereo.next() {
                return stereo.next().is_none().then_some(first);
            }
            let mut other = candidates();
            let first = other.next()?;
            other.next().is_none().then_some(first)
        })
}

pub fn pick_mic<'a>(prefs: &[String], inputs: &'a [Device], previous: Option<&str>) -> Option<&'a Device> {
    let physical = || inputs.iter().filter(|d| !d.is_cable);
    prefs.iter().find_map(|id| physical().find(|d| d.id == *id))
        .or_else(|| physical().find(|d| d.is_default))
        .or_else(|| physical().find(|d| Some(d.id.as_str()) == previous))
        .or_else(|| physical().next())
}

pub fn monitor<'a>(outputs: &'a [Device], preferred: Option<&str>) -> Option<&'a Device> {
    let physical = || outputs.iter().filter(|d| !d.is_cable);
    physical().find(|d| Some(d.id.as_str()) == preferred)
        .or_else(|| physical().find(|d| d.is_default))
        .or_else(|| physical().next())
}

#[cfg(windows)]
pub use imp::*;

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use windows::core::{Interface, GUID, HRESULT, HSTRING, IUnknown, PCWSTR};
    use windows::Win32::Devices::FunctionDiscovery::{PKEY_Device_FriendlyName, PKEY_DeviceInterface_FriendlyName};
    use windows::Win32::Media::Audio::{
        eCapture, eCommunications, eConsole, eMultimedia, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};

    pub use windows::Win32::Media::Audio::{eCapture as CAPTURE, eRender as RENDER};
    const ROLES: [ERole; 3] = [eConsole, eMultimedia, eCommunications];

    fn enumerator() -> Result<IMMDeviceEnumerator, String> {
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(|e| e.message().to_string())
    }

    fn id_of(d: &IMMDevice) -> Option<String> {
        unsafe {
            let p = d.GetId().ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const c_void));
            s
        }
    }

    fn describe(d: &IMMDevice, id: String, is_default: bool) -> Device {
        unsafe {
            let store = d.OpenPropertyStore(STGM_READ).ok();
            let property = |key| store.as_ref().and_then(|s| s.GetValue(key).ok()).map(|v| v.to_string()).unwrap_or_default();
            let name = property(&PKEY_Device_FriendlyName);
            let is_cable = is_cable_name(&name) || is_cable_name(&property(&PKEY_DeviceInterface_FriendlyName));
            Device { id, name, is_cable, is_default }
        }
    }

    fn default_id(en: &IMMDeviceEnumerator, flow: EDataFlow, role: ERole) -> Option<String> {
        let d = unsafe { en.GetDefaultAudioEndpoint(flow, role) }.ok()?;
        id_of(&d)
    }

    pub fn capture_defaults() -> Result<super::super::defaults::Roles, String> {
        let en = enumerator()?;
        Ok(ROLES.map(|role| default_id(&en, eCapture, role)))
    }

    pub fn list(flow: EDataFlow) -> Vec<Device> {
        let Ok(en) = enumerator() else { return Vec::new() };
        let default = default_id(&en, flow, eConsole);
        let mut out = Vec::new();
        unsafe {
            let Ok(col) = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else { return out };
            for i in 0..col.GetCount().unwrap_or(0) {
                let Ok(d) = col.Item(i) else { continue };
                let Some(id) = id_of(&d) else { continue };
                let is_default = default.as_ref() == Some(&id);
                out.push(describe(&d, id, is_default));
            }
        }
        out
    }

    pub fn open(id: &str) -> Result<IMMDevice, String> {
        let en = enumerator()?;
        unsafe { en.GetDevice(&HSTRING::from(id)) }.map_err(|e| format!("périphérique indisponible : {}", e.message()))
    }

    // IPolicyConfig : interface non documentée de Windows (utilisée par le panneau Son et des outils comme
    // SoundSwitch) ; c'est la seule façon de changer le périphérique par défaut.
    const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    const IID_POLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
    /// Rang de SetDefaultEndpoint dans la table de l'interface (après IUnknown et 10 méthodes).
    const SET_DEFAULT_ENDPOINT: usize = 13;
    type SetDefaultEndpoint = unsafe extern "system" fn(*mut c_void, PCWSTR, i32) -> HRESULT;

    pub fn set_default(role: usize, id: &str) -> Result<(), String> {
        unsafe {
            let unk: IUnknown = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL).map_err(|e| e.message().to_string())?;
            let mut raw: *mut c_void = std::ptr::null_mut();
            unk.query(&IID_POLICY_CONFIG, &mut raw).ok().map_err(|e| e.message().to_string())?;
            // Reprend la référence obtenue : libérée automatiquement à la fin.
            let policy = IUnknown::from_raw(raw);
            let vtable = *(policy.as_raw() as *const *const usize);
            let set: SetDefaultEndpoint = std::mem::transmute(*vtable.add(SET_DEFAULT_ENDPOINT));
            let wide = HSTRING::from(id);
            set(policy.as_raw(), PCWSTR(wide.as_ptr()), ROLES[role].0).ok().map_err(|e| e.message().to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_never_uses_the_cable_and_primary_stereo_is_preferred() {
        let device = |name: &str, cable, default| Device { id: name.into(), name: name.into(), is_cable: cable, is_default: default };
        let outputs = [device("CABLE In 16ch (VB-Audio Virtual Cable)", true, false), device("CABLE Input (VB-Audio Virtual Cable)", true, true), device("Casque USB", false, false)];
        assert_eq!(cable_endpoint(&outputs, "CABLE Input"), Some(&outputs[1]));
        assert_eq!(cable_endpoint(&outputs[..1], "CABLE Input"), Some(&outputs[0]));
        assert_eq!(monitor(&outputs, Some(&outputs[1].id)), Some(&outputs[2]));
        assert_eq!(monitor(&outputs[..2], None), None);
        let renamed = [outputs[0].clone(), device("Appels Discord", true, false)];
        assert_eq!(cable_endpoint(&renamed, "CABLE Input"), Some(&renamed[1]));
    }

    #[test]
    fn picks_preferred_mic_then_fallbacks() {
        let dev = |id: &str, cable, default| Device { id: id.into(), name: id.into(), is_cable: cable, is_default: default };
        let inputs = [dev("casque", false, false), dev("cable", true, true), dev("shure", false, false)];
        assert_eq!(pick_mic(&["shure".into(), "casque".into()], &inputs, None), Some(&inputs[2]));
        assert_eq!(pick_mic(&["absent".into(), "casque".into()], &inputs, None), Some(&inputs[0]));
        assert_eq!(pick_mic(&[], &inputs, Some("shure")), Some(&inputs[2]));
        assert_eq!(pick_mic(&["cable".into()], &inputs, None), Some(&inputs[0]));
        assert_eq!(pick_mic(&[], &inputs[1..2], None), None);
    }

    #[test]
    fn recognises_vb_cable() {
        assert!(is_cable_name("CABLE Output (VB-Audio Virtual Cable)"));
        assert!(is_cable_name("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(!is_cable_name("Microphone (Shure MV7)"));
        assert!(!is_cable_name("Casque (PRO X Wireless)"));
    }
}
