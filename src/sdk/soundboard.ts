import { createContext, useContext, useEffect, useMemo, useRef } from "react";
import { bridge, type SbStatus } from "../bridge";
import type { AppConfig, SoundboardConfig, SoundDef } from "../core/layout";
import { useShared } from "./hooks";

/**
 * Soundboard vue par les widgets (Deck) : sons de la bibliothèque, lecture, micro suivant.
 * Fournie par l'Edge et le Studio à partir de la configuration.
 */
export interface SoundboardApi {
  sounds: SoundDef[];
  enabled: boolean;
  /** Lance ou arrête un son (dans l'appel et le casque). Renvoie vrai s'il joue. */
  play: (soundId: string) => Promise<boolean>;
  stopAll: () => Promise<void>;
  /** Passe au micro suivant (ex. casque ↔ Shure). Renvoie son nom. */
  nextMic: () => Promise<string>;
}

export const SoundboardContext = createContext<SoundboardApi>({
  sounds: [],
  enabled: false,
  play: () => Promise.reject(new Error("soundboard indisponible")),
  stopAll: () => Promise.resolve(),
  nextMic: () => Promise.reject(new Error("soundboard indisponible")),
});
export const useSoundboard = () => useContext(SoundboardContext);

/** État du moteur (sons en cours, micro actif). `fast` : rafraîchi 5 fois par seconde (progressions). */
export const useSbStatus = (fast = false) => useShared<SbStatus>(fast ? "sb-status-fast" : "sb-status", bridge.sbStatus, fast ? 200 : 2000);

/** Micros réels (hors VB-CABLE), dans l'ordre des préférences puis les autres. */
export function orderedMics<D extends { id: string; isCable: boolean }>(prefs: string[], inputs: D[]): D[] {
  const real = inputs.filter((d) => !d.isCable);
  return [...prefs.map((p) => real.find((d) => d.id === p)).filter((d): d is D => !!d), ...real.filter((d) => !prefs.includes(d.id))];
}

/** Met `id` en tête des préférences de micro. */
export const preferMic = (prefs: string[], id: string) => [id, ...prefs.filter((p) => p !== id)];

/** API de la soundboard construite sur la configuration (Edge et Studio). */
export function useSoundboardApi(config: AppConfig | null, setConfig: (fn: (c: AppConfig | null) => AppConfig | null) => void): SoundboardApi {
  const sb = config?.soundboard;
  const ref = useRef<SoundboardConfig | undefined>(sb);
  ref.current = sb;
  return useMemo<SoundboardApi>(
    () => ({
      sounds: sb?.sounds ?? [],
      enabled: !!sb?.enabled,
      play: async (soundId) => {
        const s = ref.current?.sounds.find((x) => x.id === soundId);
        if (!s) throw new Error("son introuvable (supprimé de la bibliothèque ?)");
        return bridge.sbPlay(s);
      },
      stopAll: () => bridge.sbStopAll(),
      nextMic: async () => {
        const [devices, status] = await Promise.all([bridge.sbDevices(), bridge.sbStatus()]);
        const mics = orderedMics(ref.current?.mics ?? [], devices.inputs);
        if (!mics.length) throw new Error("aucun micro trouvé");
        const i = mics.findIndex((m) => m.id === status.micId);
        const next = mics[(i + 1) % mics.length];
        setConfig((c) => (c ? { ...c, soundboard: { ...c.soundboard, mics: preferMic(c.soundboard.mics, next.id) } } : c));
        return next.name;
      },
    }),
    [sb, setConfig],
  );
}

/** L'Edge pilote le moteur natif. En démo chaque fenêtre a son propre moteur simulé. */
export function useSoundboardEngine(config: AppConfig | null, setConfig: (fn: (c: AppConfig | null) => AppConfig | null) => void, active = true) {
  const sb = active ? config?.soundboard : undefined;
  const key = sb ? JSON.stringify([sb.enabled, sb.mics, sb.monitor, sb.monitorVolume, sb.callVolume, sb.switchDefault]) : "";
  useEffect(() => {
    if (!sb) return;
    const { sounds: _sounds, ...settings } = sb;
    void bridge.sbConfigure(settings).catch((e) => console.error("[soundboard]", e));
  }, [key]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    if (!active) return;
    let off: (() => void) | undefined;
    let alive = true;
    void bridge
      .onSoundboardMic((id) => setConfig((c) => (c ? { ...c, soundboard: { ...c.soundboard, mics: preferMic(c.soundboard.mics, id) } } : c)))
      .then((f) => (alive ? (off = f) : f()));
    return () => {
      alive = false;
      off?.();
    };
  }, [setConfig, active]);
}
