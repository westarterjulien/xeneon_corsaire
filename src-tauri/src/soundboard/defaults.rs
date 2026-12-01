//! Les trois rôles de capture Windows peuvent avoir des micros différents.

use super::devices::Device;
use serde::{Deserialize, Serialize};

/// Ordre Windows : console, multimédia, communications.
pub type Roles = [Option<String>; 3];

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Persisted {
    // Ces deux champs existent aussi dans les installations antérieures.
    pub previous_default: Option<String>,
    pub switched: bool,
    cable_id: Option<String>,
    originals: Roles,
}

pub struct Plan {
    pub state: Persisted,
    pub writes: Roles,
    pub chosen_mic: Option<String>,
}

impl Persisted {
    pub fn plan(&self, current: &Roles, inputs: &[Device], target: Option<&Device>) -> Plan {
        let mut state = self.clone();
        let mut writes = Roles::default();
        let mut chosen_mic = None;
        // Ancien fichier : seule l'identité du micro général était connue.
        if state.switched && state.cable_id.is_none() {
            if let Some(cable) = inputs.iter().find(|d| d.is_cable && current.iter().flatten().any(|id| id == &d.id)) {
                state.cable_id = Some(cable.id.clone());
                for (i, id) in current.iter().enumerate() {
                    if id.as_ref() == Some(&cable.id) {
                        state.originals[i] = state.previous_default.clone().filter(|prev| prev != &cable.id);
                    }
                }
            } else if inputs.is_empty() || current.iter().any(Option::is_none) {
                // L'énumération peut être temporairement vide après un débranchement.
                return Plan { state, writes, chosen_mic };
            }
        }
        for (role, current) in current.iter().enumerate() {
            let Some(id) = current.as_deref() else { continue };
            let owned = state.originals[role].is_some() && state.cable_id.as_deref() == Some(id);
            if let Some(target) = target {
                if id == target.id { continue }
                if !owned {
                    let is_mic = inputs.iter().any(|d| d.id == id && !d.is_cable);
                    if is_mic && self.switched && state.originals[role].is_some() && chosen_mic.is_none() {
                        chosen_mic = Some(id.to_owned());
                    }
                    if role == 0 && is_mic { state.previous_default = Some(id.to_owned()); }
                    state.originals[role] = Some(id.to_owned());
                }
                writes[role] = Some(target.id.clone());
            } else if owned {
                let original = state.originals[role].as_deref();
                // Un micro débranché ne doit pas laisser l'appel attaché à un câble silencieux.
                let restore = inputs.iter().find(|d| Some(d.id.as_str()) == original)
                    .or_else(|| inputs.iter().find(|d| !d.is_cable));
                writes[role] = restore.map(|d| d.id.clone());
            } else {
                // Windows ou l'utilisateur a déjà changé ce rôle.
                state.originals[role] = None;
            }
        }
        if let Some(target) = target { state.cable_id = Some(target.id.clone()); }
        state.switched = state.originals.iter().any(Option::is_some);
        Plan { state, writes, chosen_mic }
    }

    pub fn restored(&mut self, role: usize) {
        self.originals[role] = None;
        self.switched = self.originals.iter().any(Option::is_some);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, cable: bool) -> Device {
        Device { id: id.into(), name: id.into(), is_cable: cable, is_default: false }
    }
    fn roles(a: &str, b: &str, c: &str) -> Roles {
        [a, b, c].map(|s| Some(s.into()))
    }

    #[test]
    fn communications_is_routed_even_when_console_is_already_the_cable() {
        let inputs = [dev("cable", true), dev("shure", false), dev("casque", false)];
        let p = Persisted::default().plan(&roles("cable", "shure", "casque"), &inputs, Some(&inputs[0]));
        assert_eq!(p.writes, [None, Some("cable".into()), Some("cable".into())]);
        let restore = p.state.plan(&roles("cable", "cable", "cable"), &inputs, None);
        assert_eq!(restore.writes, [None, Some("shure".into()), Some("casque".into())]);
    }

    #[test]
    fn restores_only_roles_still_owned_and_remembers_a_manual_change() {
        let inputs = [dev("cable", true), dev("shure", false), dev("casque", false)];
        let p = Persisted::default().plan(&roles("shure", "shure", "casque"), &inputs, Some(&inputs[0]));
        let changed = roles("casque", "cable", "cable");
        let restore = p.state.plan(&changed, &inputs, None);
        assert_eq!(restore.writes, [None, Some("shure".into()), Some("casque".into())]);
        let resume = p.state.plan(&changed, &inputs, Some(&inputs[0]));
        assert_eq!(resume.chosen_mic.as_deref(), Some("casque"));
        assert_eq!(resume.state.originals[0].as_deref(), Some("casque"));
    }

    #[test]
    fn old_state_recovers_after_a_crash_without_overwriting_a_new_default() {
        let inputs = [dev("cable", true), dev("micro", false)];
        let old: Persisted = serde_json::from_str(r#"{"previousDefault":"micro","switched":true}"#).unwrap();
        let unplugged = old.plan(&Roles::default(), &[], None);
        assert_eq!(unplugged.state, old);
        let p = old.plan(&roles("cable", "micro", "cable"), &inputs, None);
        assert_eq!(p.writes, [Some("micro".into()), None, Some("micro".into())]);
    }
}
