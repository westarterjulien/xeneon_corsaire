import { COLORS, newId, type DeckButton } from "../widgets/deck/model";
import { createInstance, uid, type Page, type SoundDef } from "./layout";

/** Couleurs franches pour les touches de son (sans le neutre ni le blanc). */
const SOUND_COLORS = COLORS.filter((c) => c && c !== "#f5f5f5");

export const soundKey = (s: SoundDef, i: number): DeckButton => ({
  id: newId(),
  label: s.name,
  icon: "music",
  color: SOUND_COLORS[i % SOUND_COLORS.length],
  steps: [{ kind: "sound", soundId: s.id }],
});

const controlKeys = (): DeckButton[] => [
  { id: newId(), label: "Tout arrêter", icon: "pause", color: "#dc2626", steps: [{ kind: "stopSounds" }] },
  { id: newId(), label: "Micro", icon: "mic", steps: [{ kind: "micNext" }] },
];

/** Page entière façon Stream Deck : une touche par son, plus « Tout arrêter » et « Micro ». */
export function buildStreamDeckPage(sounds: SoundDef[]): Page {
  const deck = createInstance("deck", { x: 0, y: 0, w: 16, h: 4 });
  deck.settings = { ...deck.settings, title: "", columns: 8, buttons: [...sounds.map(soundKey), ...controlKeys()], states: {} };
  return { id: uid(), name: "Stream Deck", kind: "streamdeck", widgets: [deck] };
}

/** Ajoute à la page Stream Deck les sons qui n'y ont pas encore de touche (avant les touches de contrôle). */
export function addMissingSounds(page: Page, sounds: SoundDef[]): { page: Page; added: number } {
  const deck = page.widgets.find((w) => w.type === "deck");
  if (!deck) return { page, added: 0 };
  const buttons = (Array.isArray(deck.settings.buttons) ? deck.settings.buttons : []) as DeckButton[];
  const used = new Set<string>();
  const walk = (list: DeckButton[]) =>
    list.forEach((b) => {
      b.steps.forEach((s) => s.kind === "sound" && used.add(s.soundId));
      if (b.children) walk(b.children);
    });
  walk(buttons);
  const missing = sounds.filter((s) => !used.has(s.id));
  if (!missing.length) return { page, added: 0 };
  const firstControl = buttons.findIndex((b) => b.steps.some((s) => s.kind === "stopSounds" || s.kind === "micNext"));
  const at = firstControl < 0 ? buttons.length : firstControl;
  const fresh = missing.map((s, i) => soundKey(s, used.size + i));
  const next = [...buttons.slice(0, at), ...fresh, ...buttons.slice(at)];
  return { page: { ...page, widgets: page.widgets.map((w) => (w.id === deck.id ? { ...w, settings: { ...w.settings, buttons: next } } : w)) }, added: missing.length };
}

/** Retire les touches d'un son supprimé (partout où il est utilisé). */
export function removeSoundKeys(pages: Page[], soundId: string): Page[] {
  const strip = (list: DeckButton[]): DeckButton[] =>
    list
      .filter((b) => !(b.steps.length === 1 && b.steps[0].kind === "sound" && b.steps[0].soundId === soundId))
      .map((b) => ({ ...b, steps: b.steps.filter((s) => !(s.kind === "sound" && s.soundId === soundId)), ...(b.children ? { children: strip(b.children) } : {}) }));
  return pages.map((p) => ({
    ...p,
    widgets: p.widgets.map((w) => (w.type === "deck" && Array.isArray(w.settings.buttons) ? { ...w, settings: { ...w.settings, buttons: strip(w.settings.buttons as DeckButton[]) } } : w)),
  }));
}
