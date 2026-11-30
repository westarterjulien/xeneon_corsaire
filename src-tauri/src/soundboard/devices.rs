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

#[cfg(windows)]
pub use imp::*;

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use windows::core::{Interface, GUID, HRESULT, HSTRING, IUnknown, PCWSTR};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::{
        eCapture, eCommunications, eConsole, eMultimedia, eRender, EDataFlow, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};

    pub use windows::Win32::Media::Audio::{eCapture as CAPTURE, eRender as RENDER};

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

    fn name_of(d: &IMMDevice) -> String {
        unsafe {
            d.OpenPropertyStore(STGM_READ)
                .and_then(|s| s.GetValue(&PKEY_Device_FriendlyName))
                .map(|v| v.to_string())
                .unwrap_or_default()
        }
    }

    pub fn default_id(flow: EDataFlow) -> Option<String> {
        let en = enumerator().ok()?;
        let d = unsafe { en.GetDefaultAudioEndpoint(flow, eConsole) }.ok()?;
        id_of(&d)
    }

    pub fn list(flow: EDataFlow) -> Vec<Device> {
        let Ok(en) = enumerator() else { return Vec::new() };
        let default = default_id(flow);
        let mut out = Vec::new();
        unsafe {
            let Ok(col) = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else { return out };
            for i in 0..col.GetCount().unwrap_or(0) {
                let Ok(d) = col.Item(i) else { continue };
                let Some(id) = id_of(&d) else { continue };
                let name = name_of(&d);
                out.push(Device { is_cable: is_cable_name(&name), is_default: default.as_deref() == Some(id.as_str()), id, name });
            }
        }
        out
    }

    pub fn open(id: &str) -> Result<IMMDevice, String> {
        let en = enumerator()?;
        unsafe { en.GetDevice(&HSTRING::from(id)) }.map_err(|e| format!("périphérique indisponible : {}", e.message()))
    }

    pub fn open_default(flow: EDataFlow) -> Result<IMMDevice, String> {
        let en = enumerator()?;
        unsafe { en.GetDefaultAudioEndpoint(flow, eConsole) }.map_err(|e| e.message().to_string())
    }

    /// « CABLE Input » (sortie où l'on écrit) et « CABLE Output » (micro virtuel lu par les applis d'appel).
    pub fn cable() -> (Option<Device>, Option<Device>) {
        (list(eRender).into_iter().find(|d| d.is_cable), list(eCapture).into_iter().find(|d| d.is_cable))
    }

    // IPolicyConfig : interface non documentée de Windows (utilisée par le panneau Son et des outils comme
    // SoundSwitch) ; c'est la seule façon de changer le périphérique par défaut.
    const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    const IID_POLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
    /// Rang de SetDefaultEndpoint dans la table de l'interface (après IUnknown et 10 méthodes).
    const SET_DEFAULT_ENDPOINT: usize = 13;
    type SetDefaultEndpoint = unsafe extern "system" fn(*mut c_void, PCWSTR, i32) -> HRESULT;

    /// Change le micro (ou la sortie) par défaut pour tous les usages : applis, multimédia, communications.
    pub fn set_default(id: &str) -> Result<(), String> {
        unsafe {
            let unk: IUnknown = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL).map_err(|e| e.message().to_string())?;
            let mut raw: *mut c_void = std::ptr::null_mut();
            unk.query(&IID_POLICY_CONFIG, &mut raw).ok().map_err(|e| e.message().to_string())?;
            // Reprend la référence obtenue : libérée automatiquement à la fin.
            let policy = IUnknown::from_raw(raw);
            let vtable = *(policy.as_raw() as *const *const usize);
            let set: SetDefaultEndpoint = std::mem::transmute(*vtable.add(SET_DEFAULT_ENDPOINT));
            let wide = HSTRING::from(id);
            for role in [eConsole, eMultimedia, eCommunications] {
                set(policy.as_raw(), PCWSTR(wide.as_ptr()), role.0).ok().map_err(|e| e.message().to_string())?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::is_cable_name;

    #[test]
    fn recognises_vb_cable() {
        assert!(is_cable_name("CABLE Output (VB-Audio Virtual Cable)"));
        assert!(is_cable_name("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(!is_cable_name("Microphone (Shure MV7)"));
        assert!(!is_cable_name("Casque (PRO X Wireless)"));
    }
}
