import { useEffect, useState, type CSSProperties, type Dispatch, type ReactNode, type SetStateAction } from "react";
import { bridge, isTauri, type SbDevices } from "../bridge";
import type { AppConfig, SoundboardConfig, SoundDef } from "../core/layout";
import { addMissingSounds, buildStreamDeckPage, removeSoundKeys } from "../core/streamdeck";
import { Icon } from "../sdk/icons";
import { orderedMics, preferMic, useSbStatus } from "../sdk/soundboard";

const VBCABLE_URL = "https://vb-audio.com/Cable/";

const duration = (s: number) => {
  const t = Math.max(0, Math.round(s));
  return `${Math.floor(t / 60)}:${String(t % 60).padStart(2, "0")}`;
};

const openUrl = (url: string) => (isTauri ? void bridge.runAction({ kind: "open", target: url }) : window.open(url, "_blank", "noopener"));

function Section({ title, icon, action, children }: { title: string; icon: string; action?: ReactNode; children: ReactNode }) {
  return (
    <section className="sb-card">
      <header className="sb-card-head">
        <h3><Icon name={icon} /> {title}</h3>
        {action}
      </header>
      {children}
    </section>
  );
}

function Range({ label, value, max = 1, onChange }: { label: string; value: number; max?: number; onChange: (v: number) => void }) {
  return (
    <label className="sb-range">
      <span className="sb-range-label">{label}</span>
      <input type="range" min={0} max={max} step={0.01} value={value} onChange={(e) => onChange(Number(e.target.value))} style={{ "--v": `${(value / max) * 100}%` } as CSSProperties} />
      <span className="sb-range-val">{Math.round(value * 100)} %</span>
    </label>
  );
}

/** Studio → Soundboard : moteur, micro, volumes, bibliothèque de sons, page Stream Deck. */
export function SoundboardPanel({ config, setConfig, onShowPage }: { config: AppConfig; setConfig: Dispatch<SetStateAction<AppConfig | null>>; onShowPage: (index: number) => void }) {
  const sb = config.soundboard;
  const patch = (p: Partial<SoundboardConfig>) => setConfig((c) => (c ? { ...c, soundboard: { ...c.soundboard, ...p } } : c));
  const patchSound = (id: string, p: Partial<SoundDef>) => setConfig((c) => (c ? { ...c, soundboard: { ...c.soundboard, sounds: c.soundboard.sounds.map((s) => (s.id === id ? { ...s, ...p } : s)) } } : c));
  const { value: status, error: statusError } = useSbStatus(true);
  const [devices, setDevices] = useState<SbDevices | null>(null);
  const [adding, setAdding] = useState(false);
  const [notice, setNotice] = useState<{ ok: boolean; msg: string } | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    const load = () => bridge.sbDevices().then((d) => alive && setDevices(d)).catch(() => {});
    void load();
    const id = window.setInterval(load, 4000); // micro branché / débranché
    return () => {
      alive = false;
      window.clearInterval(id);
    };
  }, []);

  const say = (ok: boolean, msg: string) => {
    setNotice({ ok, msg });
    window.setTimeout(() => setNotice((n) => (n?.msg === msg ? null : n)), 5000);
  };

  const mics = devices ? orderedMics(sb.mics, devices.inputs) : [];
  const outputs = devices?.outputs.filter((d) => !d.isCable) ?? [];
  const playing = new Map((status?.playing ?? []).map((p) => [p.id, p]));
  const cableOk = !!status?.cable;
  const deckIndex = config.pages.findIndex((p) => p.kind === "streamdeck");
  const deckPage = deckIndex >= 0 ? config.pages[deckIndex] : null;
  const missing = deckPage ? addMissingSounds(deckPage, sb.sounds).added : 0;

  const moveMic = (id: string, dir: -1 | 1) => {
    const order = mics.map((m) => m.id);
    const i = order.indexOf(id);
    const j = i + dir;
    if (i < 0 || j < 0 || j >= order.length) return;
    [order[i], order[j]] = [order[j], order[i]];
    patch({ mics: order });
  };

  const add = async () => {
    setAdding(true);
    try {
      const files = await bridge.soundsAdd();
      if (files.length) {
        setConfig((c) =>
          c ? { ...c, soundboard: { ...c.soundboard, sounds: [...c.soundboard.sounds, ...files.map((f) => ({ id: f.id, name: f.name, file: f.file, duration: f.duration, volume: 1, start: 0, end: 0 }))] } } : c,
        );
        say(true, files.length > 1 ? `${files.length} sons ajoutés.` : `« ${files[0].name} » ajouté.`);
      }
    } catch (e) {
      say(false, String(e).replace(/^Error: /, ""));
    } finally {
      setAdding(false);
    }
  };

  const remove = async (s: SoundDef) => {
    setConfirmDelete(null);
    try {
      await bridge.soundsRemove(s.id, s.file);
      setConfig((c) => (c ? { ...c, pages: removeSoundKeys(c.pages, s.id), soundboard: { ...c.soundboard, sounds: c.soundboard.sounds.filter((x) => x.id !== s.id) } } : c));
    } catch (e) {
      say(false, `Suppression impossible : ${String(e).replace(/^Error: /, "")}`);
    }
  };

  const play = async (s: SoundDef, toCall: boolean) => {
    try {
      await bridge.sbPlay(s, toCall);
    } catch (e) {
      say(false, String(e).replace(/^Error: /, ""));
    }
  };

  const createDeck = () => {
    const page = buildStreamDeckPage(sb.sounds);
    setConfig((c) => (c ? { ...c, pages: [...c.pages, page] } : c));
    onShowPage(config.pages.length);
  };

  const fillDeck = () => {
    if (!deckPage) return;
    const { page, added } = addMissingSounds(deckPage, sb.sounds);
    setConfig((c) => (c ? { ...c, pages: c.pages.map((p) => (p.id === page.id ? page : p)) } : c));
    say(true, `${added} touche${added > 1 ? "s" : ""} ajoutée${added > 1 ? "s" : ""}.`);
  };

  // ---------- État ----------
  let state: { tone: "off" | "ok" | "warn" | "err"; title: string; detail: string };
  if (!sb.enabled) state = { tone: "off", title: "Désactivée", detail: status?.error ?? "Active la soundboard pour utiliser les touches de son." };
  else if (statusError) state = { tone: "err", title: "État audio indisponible", detail: statusError };
  else if (!status?.running) state = { tone: "err", title: "Arrêtée", detail: status?.error ?? "Démarrage…" };
  else if (!status.callDevice) state = { tone: "warn", title: "Envoi dans l’appel indisponible", detail: status.error ?? "Vérifie que CABLE Input et CABLE Output sont activés dans Windows." };
  else
    state = {
      tone: status.error || sb.callVolume === 0 ? "warn" : "ok",
      title: "En marche",
      detail: status.error ?? (sb.callVolume === 0 ? "Le volume des sons dans l’appel est à zéro." : `${status.mic ?? "Sons du Deck"} → ${status.callDevice}`),
    };

  return (
    <div className="sb">
      <div className={`sb-hero is-${state.tone}`}>
        <label className="sx-switch sb-main-switch">
          <input type="checkbox" checked={sb.enabled} onChange={(e) => patch({ enabled: e.target.checked })} />
          <span className="sx-switch-ui" />
        </label>
        <div className="sb-hero-text">
          <b>Soundboard · {state.title}</b>
          <small>{state.detail}</small>
        </div>
        <span className="sb-dot" />
      </div>

      {sb.enabled && status?.callDevice && (
        <Section title="Envoi vers l’appel" icon="mic">
          <label className="sb-signal">
            {isTauri ? "Signal envoyé à VB-CABLE" : "Signal simulé vers VB-CABLE"}
            <meter min={0} max={1} value={status.callPeak} />
          </label>
          <p className="sb-help">
            Dans Discord, ouvre <b>Voix et vidéo</b>, choisis <b>{status.callDevice}</b> comme périphérique d’entrée et ton casque en sortie.
            Clique sur <b>Tester dans l’appel</b> pour vérifier que le niveau monte. Le bouton ▶ sert à écouter au casque.
          </p>
        </Section>
      )}

      {sb.enabled && status && !cableOk && (
        <div className="sb-install">
          <div>
            <b>Installer VB-CABLE (gratuit, une seule fois)</b>
            <ol>
              <li>Télécharge le pack VB-CABLE et décompresse-le.</li>
              <li>Clic droit sur <code>VBCABLE_Setup_x64.exe</code> → <i>Exécuter en tant qu'administrateur</i> → <i>Install Driver</i>.</li>
              <li>Redémarre le PC. Edge Studio le détecte tout seul.</li>
            </ol>
          </div>
          <button className="sx-btn" onClick={() => openUrl(VBCABLE_URL)}><Icon name="link" /> Télécharger VB-CABLE</button>
        </div>
      )}

      <div className="sb-cols">
        <div className="sb-col">
          <Section title="Micro" icon="mic">
            {!devices && <p className="sb-empty">Recherche des micros…</p>}
            {devices && !mics.length && <p className="sb-empty">Aucun micro branché.</p>}
            <ul className="sb-mics">
              {mics.map((m, i) => {
                const active = status?.micId === m.id;
                return (
                  <li key={m.id} className={active ? "is-active" : ""}>
                    <span className="sb-mic-rank">{i + 1}</span>
                    <span className="sb-mic-name" title={m.name}>{m.name}</span>
                    {active ? <span className="sb-badge">Actif</span> : <button className="sb-link" onClick={() => patch({ mics: preferMic(mics.map((x) => x.id), m.id) })}>Utiliser</button>}
                    <button className="sx-icon-btn sb-mini" onClick={() => moveMic(m.id, -1)} disabled={i === 0} aria-label="Monter"><Icon name="up" /></button>
                    <button className="sx-icon-btn sb-mini" onClick={() => moveMic(m.id, 1)} disabled={i === mics.length - 1} aria-label="Descendre"><Icon name="down" /></button>
                  </li>
                );
              })}
            </ul>
            <p className="sb-help">
              Le premier micro branché de la liste est utilisé. Tu peux aussi changer de micro dans les paramètres son de Windows : Edge Studio le reprend
              automatiquement. Sur l'Edge, une touche « Micro » passe de l'un à l'autre.
            </p>
            <label className="sx-switch">
              <input type="checkbox" checked={sb.switchDefault} onChange={(e) => patch({ switchDefault: e.target.checked })} />
              <span className="sx-switch-ui" />
              <span>
                <b>Micro par défaut automatique</b>
                <small>
                  Windows utilise le câble pour les applications et les communications une fois le mixage prêt. Les micros d’origine sont rétablis à l’arrêt.
                  {status?.defaultSwitched && " Le câble est sélectionné pour les trois rôles Windows."}
                </small>
              </span>
            </label>
            {!sb.switchDefault && <p className="sb-help">Choisis alors « CABLE Output (VB-Audio Virtual Cable) » comme micro dans chaque appli d'appel.</p>}
          </Section>

          <Section title="Volumes" icon="volume">
            <Range label="Sons dans l'appel" value={sb.callVolume} onChange={(v) => patch({ callVolume: v })} />
            <Range label="Sons dans ton casque" value={sb.monitorVolume} onChange={(v) => patch({ monitorVolume: v })} />
            <label className="sb-field">
              <span className="sb-range-label">Retour sur</span>
              <select className="sx-input" value={sb.monitor ?? ""} onChange={(e) => patch({ monitor: e.target.value || null })}>
                <option value="">Sortie par défaut de Windows</option>
                {outputs.map((o) => (
                  <option key={o.id} value={o.id}>{o.name}</option>
                ))}
              </select>
            </label>
          </Section>

          <div className="sb-tip">
            <Icon name="bulb" />
            <p>
              Si ta voix passe mais que Discord coupe les sons, essaie la suppression du bruit sur <b>Aucune</b> dans Voix et vidéo.
              En mode Appuyer pour parler, maintiens la touche pendant le son. Dans Teams, essaie le mode musique haute fidélité. Dans Meet, essaie de désactiver la réduction du bruit.
            </p>
          </div>
        </div>

        <div className="sb-col">
          <Section
            title={`Sons${sb.sounds.length ? ` · ${sb.sounds.length}` : ""}`}
            icon="music"
            action={
              <button className="sx-btn" onClick={() => void add()} disabled={adding}>
                <Icon name="plus" /> {adding ? "Ajout…" : "Ajouter des sons"}
              </button>
            }
          >
            {notice && <p className={`sb-notice ${notice.ok ? "is-ok" : "is-err"}`}>{notice.msg}</p>}
            {!sb.sounds.length && (
              <p className="sb-empty">
                Aucun son pour l'instant. Choisis des MP3, WAV, OGG ou FLAC : ils sont copiés dans Edge Studio, tu peux ensuite déplacer ou supprimer les originaux.
              </p>
            )}
            <ul className="sb-sounds">
              {sb.sounds.map((s) => {
                const p = playing.get(s.id);
                const len = (s.end > 0 ? s.end : s.duration) - s.start;
                return (
                  <li key={s.id} className={p ? "is-playing" : ""}>
                    <button className="sb-play" onClick={() => void play(s, false)} title={p ? "Arrêter" : "Écouter (dans ton casque seulement)"} aria-label={p ? "Arrêter" : "Écouter"}>
                      <Icon name={p ? "pause" : "play"} />
                    </button>
                    <div className="sb-sound-main">
                      <input className="sb-name" value={s.name} onChange={(e) => patchSound(s.id, { name: e.target.value })} aria-label="Nom du son" />
                      <div className="sb-sound-meta">
                        <span>{p ? `${duration(p.pos)} / ${duration(p.len)}` : duration(len)}</span>
                        <input
                          type="range"
                          min={0}
                          max={1.5}
                          step={0.05}
                          value={s.volume}
                          onChange={(e) => patchSound(s.id, { volume: Number(e.target.value) })}
                          style={{ "--v": `${(s.volume / 1.5) * 100}%` } as CSSProperties}
                          aria-label={`Volume de ${s.name}`}
                        />
                        <span className="sb-vol">{Math.round(s.volume * 100)} %</span>
                      </div>
                      {p && <span className="sb-progress" style={{ "--p": p.len ? p.pos / p.len : 0 } as CSSProperties} />}
                    </div>
                    <button className="sx-btn" onClick={() => void play(s, true)} title="Envoyer ce son vers le micro virtuel" aria-label="Tester dans l'appel">
                      <Icon name="chat" /> Tester dans l’appel
                    </button>
                    {confirmDelete === s.id ? (
                      <button className="sx-btn sx-btn-danger sb-confirm" onClick={() => void remove(s)}>Supprimer ?</button>
                    ) : (
                      <button className="sx-icon-btn sb-del" onClick={() => setConfirmDelete(s.id)} aria-label={`Supprimer ${s.name}`}>
                        <Icon name="close" />
                      </button>
                    )}
                  </li>
                );
              })}
            </ul>
          </Section>

          <Section title="Stream Deck" icon="grid">
            {deckPage ? (
              <>
                <p className="sb-help">
                  Page « {deckPage.name} » sur l'Edge : une touche par son, « Tout arrêter » et « Micro ». Modifie-la comme n'importe quel Deck (sélectionne-la dans
                  l'aperçu).
                </p>
                <div className="sx-row">
                  <button className="sx-btn" onClick={() => onShowPage(deckIndex)}><Icon name="arrow" /> Afficher la page</button>
                  <button className="sx-btn" onClick={fillDeck} disabled={!missing}>
                    <Icon name="plus" /> {missing ? `Ajouter ${missing} nouveau${missing > 1 ? "x" : ""} son${missing > 1 ? "s" : ""}` : "Tous les sons y sont"}
                  </button>
                </div>
              </>
            ) : (
              <>
                <p className="sb-help">Crée une page entière de grosses touches sur l'Edge : tes sons, « Tout arrêter » et « Micro ». Tes autres pages ne changent pas.</p>
                <button className="sx-btn sx-btn-wide" onClick={createDeck}><Icon name="plus" /> Créer la page Stream Deck</button>
              </>
            )}
          </Section>
        </div>
      </div>
    </div>
  );
}
