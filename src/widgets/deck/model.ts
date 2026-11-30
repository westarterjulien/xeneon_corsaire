import { bridge, type Action, type InstalledApp } from "../../bridge";
import { changeBrightness, type BrightnessTarget, type SoftDimApi } from "../../sdk/brightness";
import type { SoundboardApi } from "../../sdk/soundboard";

/** Réglage de luminosité : valeur fixe, ou plus / moins un écart (en %). */
export interface BrightnessStep {
  kind: "brightness";
  target: BrightnessTarget;
  mode: "set" | "up" | "down";
  value: number;
}

/** Étape d'un bouton : une action, une pause, basculer la sourdine du micro / du son, la luminosité, ou la soundboard. */
export type Step =
  | Action
  | { kind: "delay"; ms: number }
  | { kind: "audio"; target: "input" | "output" }
  | BrightnessStep
  /** Joue (ou arrête) un son de la soundboard, entendu dans les appels. */
  | { kind: "sound"; soundId: string }
  | { kind: "stopSounds" }
  /** Passe au micro suivant (casque ↔ Shure…). */
  | { kind: "micNext" };

/** Ce dont les étapes ont besoin en dehors du backend. */
export interface StepContext {
  softDim?: SoftDimApi;
  soundboard?: SoundboardApi;
}

/** Son joué par un bouton (première étape « son »), pour afficher sa progression. */
export const soundOf = (steps: Step[]) => steps.find((s): s is { kind: "sound"; soundId: string } => s.kind === "sound")?.soundId;

export interface ButtonImage {
  /** data: URL (PNG redimensionné ou SVG), enregistrée dans la configuration. */
  src: string;
  /** Monochrome : l'image est teintée comme une icône (logos de marque). */
  mono: boolean;
}

export interface ButtonFace {
  label: string;
  /** Nom d'icône de la bibliothèque. */
  icon?: string;
  /** Vraie icône d'un logiciel installé. */
  app?: InstalledApp;
  /** Logo de marque ou image perso (prioritaire sur `app` et `icon`). */
  image?: ButtonImage;
  /** Couleur du bouton (#rrggbb) : fond plein. */
  color?: string;
}

export interface DeckButton extends ButtonFace {
  id: string;
  steps: Step[];
  /** Bouton à deux états : second visuel et secondes étapes, exécutées un appui sur deux. */
  alt?: ButtonFace & { steps: Step[] };
  /** Dossier : sous-grille de boutons. */
  children?: DeckButton[];
}

export const newId = () => Math.random().toString(36).slice(2, 9);

/** Couleurs franches (fond plein). "" = bouton neutre au trait. */
export const COLORS = ["", "#2563eb", "#16a34a", "#eab308", "#f97316", "#dc2626", "#db2777", "#9333ea", "#0891b2", "#f5f5f5"];

/** Texte sombre sur les couleurs claires, blanc sinon. */
export function onColor(hex?: string): string {
  if (!hex || !/^#[0-9a-f]{6}$/i.test(hex)) return "var(--text)";
  const n = parseInt(hex.slice(1), 16);
  const [r, g, b] = [(n >> 16) & 255, (n >> 8) & 255, n & 255];
  return 0.299 * r + 0.587 * g + 0.114 * b > 170 ? "#111" : "#fff";
}

const sleep = (ms: number) => new Promise((r) => window.setTimeout(r, ms));

/** Exécute les étapes dans l'ordre ; s'arrête à la première erreur. */
export async function runSteps(steps: Step[], goTo: (page: number) => void, ctx: StepContext = {}) {
  for (const s of steps) {
    if (s.kind === "delay") await sleep(Math.max(0, Math.min(60_000, Number(s.ms) || 0)));
    else if (s.kind === "page") goTo(s.page);
    else if (s.kind === "brightness") await changeBrightness(s.target, s.mode, Math.max(0, Math.min(100, Number(s.value) || 0)), ctx.softDim);
    else if (s.kind === "sound") {
      if (!ctx.soundboard) throw new Error("soundboard indisponible");
      await ctx.soundboard.play(s.soundId);
    } else if (s.kind === "stopSounds") await bridge.sbStopAll();
    else if (s.kind === "micNext") {
      if (!ctx.soundboard) throw new Error("soundboard indisponible");
      await ctx.soundboard.nextMic();
    }
    else if (s.kind === "audio") {
      const st = await bridge.audioState();
      const cur = s.target === "input" ? st.input : st.output;
      await bridge.audioSet(s.target, { muted: !cur?.muted });
    } else await bridge.runAction(s);
  }
}

/** Retrouve la liste de boutons au bout d'un chemin de dossiers. */
export function atPath(buttons: DeckButton[], path: string[]): DeckButton[] {
  let list = buttons;
  for (const id of path) list = list.find((b) => b.id === id)?.children ?? [];
  return list;
}

/** Remplace la liste au bout du chemin (immuable). */
export function setAtPath(buttons: DeckButton[], path: string[], next: DeckButton[]): DeckButton[] {
  if (!path.length) return next;
  const [head, ...rest] = path;
  return buttons.map((b) => (b.id === head ? { ...b, children: setAtPath(b.children ?? [], rest, next) } : b));
}

export const DEFAULT_DECK: DeckButton[] = [
  { id: "cap", label: "Capture", icon: "camera", color: "#2563eb", steps: [{ kind: "keys", keys: "win+shift+s" }] },
  {
    id: "mic",
    label: "Micro",
    icon: "mic",
    steps: [{ kind: "audio", target: "input" }],
    alt: { label: "Micro coupé", icon: "mic-off", color: "#dc2626", steps: [{ kind: "audio", target: "input" }] },
  },
  { id: "lock", label: "Verrouiller", icon: "lock", steps: [{ kind: "command", command: "rundll32.exe user32.dll,LockWorkStation" }] },
  {
    id: "tools",
    label: "Outils",
    icon: "folder",
    steps: [],
    children: [
      { id: "calc", label: "Calculatrice", icon: "calculator", steps: [{ kind: "command", command: "calc.exe" }] },
      { id: "files", label: "Fichiers", icon: "folder", steps: [{ kind: "keys", keys: "win+e" }] },
      { id: "task", label: "Gestionnaire", icon: "activity", steps: [{ kind: "keys", keys: "ctrl+shift+esc" }] },
      { id: "set", label: "Paramètres", icon: "settings", steps: [{ kind: "open", target: "ms-settings:" }] },
    ],
  },
  { id: "pp", label: "Lecture", icon: "play", steps: [{ kind: "media", command: "play_pause" }] },
  { id: "next", label: "Suivant", icon: "next", steps: [{ kind: "media", command: "next" }] },
];

/** Dossier prêt à l'emploi pour ShareX (ordres en ligne de commande : indépendants de tes raccourcis ShareX). */
export function sharexFolder(path: string): DeckButton {
  const run = (arg: string): Step[] => [{ kind: "run", program: path, args: [arg] }];
  return {
    id: newId(),
    label: "ShareX",
    icon: "camera",
    color: "#2563eb",
    steps: [],
    children: [
      { id: newId(), label: "Zone", icon: "camera", color: "#2563eb", steps: run("-RectangleRegion") },
      { id: newId(), label: "Écran", icon: "grid", color: "#2563eb", steps: run("-PrintScreen") },
      { id: newId(), label: "Fenêtre", icon: "layers", color: "#2563eb", steps: run("-ActiveWindow") },
      {
        id: newId(),
        label: "Vidéo",
        icon: "record",
        color: "#dc2626",
        steps: run("-ScreenRecorder"),
        alt: { label: "Arrêter", icon: "pause", color: "#dc2626", steps: run("-StopScreenRecording") },
      },
      {
        id: newId(),
        label: "GIF",
        icon: "clip",
        color: "#9333ea",
        steps: run("-ScreenRecorderGIF"),
        alt: { label: "Arrêter", icon: "pause", color: "#9333ea", steps: run("-StopScreenRecording") },
      },
      { id: newId(), label: "Texte (OCR)", icon: "clipboard", color: "#0891b2", steps: run("-OCR") },
      { id: newId(), label: "Défilement", icon: "down", color: "#0891b2", steps: run("-ScrollingCapture") },
      { id: newId(), label: "Couleur", icon: "drop", color: "#db2777", steps: run("-ScreenColorPicker") },
    ],
  };
}
