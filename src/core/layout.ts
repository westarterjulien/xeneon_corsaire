import { defaultSettings, widgetRegistry } from "../sdk/registry";

/** Grille de l'écran : 16 × 4 cellules sur 2560 × 720 (≈ 147 × 163 px par cellule). */
export const GRID = { cols: 16, rows: 4 } as const;

export interface WidgetInstance {
  id: string;
  type: string;
  x: number;
  y: number;
  w: number;
  h: number;
  settings: Record<string, unknown>;
}

export interface PageAuto {
  /** Exécutables (sans .exe, en minuscules) qui affichent cette page quand ils sont au premier plan. */
  apps: string[];
  /** Toute appli en plein écran (jeux, vidéos). */
  fullscreen: boolean;
}

export interface Page {
  id: string;
  name: string;
  widgets: WidgetInstance[];
  auto?: PageAuto;
  /** Page créée par « Stream Deck » (Studio → Soundboard). */
  kind?: "streamdeck";
}

export interface NightMode {
  enabled: boolean;
  /** "HH:MM" */
  from: string;
  to: string;
  mode: "dim" | "clock";
  /** Assombrissement en % (mode « dim »). */
  level: number;
  /** Baisser aussi le vrai rétroéclairage de l'Edge (DDC/CI), restauré au réveil. */
  backlight: boolean;
  /** Luminosité de l'Edge pendant la nuit, en %. */
  backlightLevel: number;
}

/** Son de la soundboard : fichier copié dans le dossier de l'appli. */
export interface SoundDef {
  id: string;
  name: string;
  /** Nom du fichier dans le dossier des sons (géré par l'appli). */
  file: string;
  /** 0 à 1,5 (1 = volume d'origine). */
  volume: number;
  /** Passage à jouer, en secondes (end = 0 : jusqu'à la fin). */
  start: number;
  end: number;
  duration: number;
}

export interface SoundboardConfig {
  enabled: boolean;
  /** Micros par ordre de préférence (identifiants Windows). */
  mics: string[];
  /** Sortie du retour casque (null : sortie par défaut). */
  monitor: string | null;
  /** Volume des sons dans ton casque, 0 à 1. */
  monitorVolume: number;
  /** Volume des sons dans l'appel, 0 à 1. */
  callVolume: number;
  /** « CABLE Output » devient le micro par défaut de Windows tant qu'Edge Studio tourne. */
  switchDefault: boolean;
  sounds: SoundDef[];
}

export const defaultSoundboard = (): SoundboardConfig => ({
  enabled: false,
  mics: [],
  monitor: null,
  monitorVolume: 0.6,
  callVolume: 0.8,
  switchDefault: true,
  sounds: [],
});

const clamp01 = (v: unknown, d: number, max = 1) => (typeof v === "number" && isFinite(v) ? Math.max(0, Math.min(max, v)) : d);

function sanitizeSoundboard(raw: unknown): SoundboardConfig {
  const base = defaultSoundboard();
  if (!raw || typeof raw !== "object") return base;
  const r = raw as Partial<SoundboardConfig>;
  return {
    enabled: !!r.enabled,
    mics: Array.isArray(r.mics) ? r.mics.filter((m) => typeof m === "string") : [],
    monitor: typeof r.monitor === "string" ? r.monitor : null,
    monitorVolume: clamp01(r.monitorVolume, base.monitorVolume),
    callVolume: clamp01(r.callVolume, base.callVolume),
    switchDefault: r.switchDefault !== false,
    sounds: Array.isArray(r.sounds)
      ? r.sounds
          .filter((s) => s && typeof s.id === "string" && typeof s.file === "string")
          .map((s) => ({
            id: s.id,
            name: String(s.name ?? "Son"),
            file: s.file,
            volume: clamp01(s.volume, 1, 1.5),
            start: Math.max(0, Number(s.start) || 0),
            end: Math.max(0, Number(s.end) || 0),
            duration: Math.max(0, Number(s.duration) || 0),
          }))
      : [],
  };
}

export interface AppConfig {
  version: 1;
  theme: { accent: string; background: string };
  display: {
    monitor: string | null;
    hideTaskbar: boolean;
    /** Toucher l'Edge ne prend ni le focus ni la souris de l'appli en cours (jeu en plein écran). */
    keepFocus: boolean;
    /** Voile logiciel permanent sur l'Edge, en % (secours quand l'écran ne répond pas au DDC/CI). */
    softDim: number;
  };
  night: NightMode;
  /** Mise à jour automatique depuis les Releases GitHub. */
  updates: { auto: boolean };
  /** Sons joués dans les appels (micro virtuel VB-CABLE). */
  soundboard: SoundboardConfig;
  pages: Page[];
}

export const uid = () => Math.random().toString(36).slice(2, 10);

export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

const overlaps = (a: Rect, b: Rect) => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;

export const fitsGrid = (r: Rect) => r.x >= 0 && r.y >= 0 && r.w >= 1 && r.h >= 1 && r.x + r.w <= GRID.cols && r.y + r.h <= GRID.rows;

export function isFree(page: Page, r: Rect, ignoreId?: string) {
  return fitsGrid(r) && page.widgets.every((w) => w.id === ignoreId || !overlaps(w, r));
}

export function findFreeSpot(page: Page, w: number, h: number): Rect | null {
  for (let y = 0; y + h <= GRID.rows; y++) for (let x = 0; x + w <= GRID.cols; x++) if (isFree(page, { x, y, w, h })) return { x, y, w, h };
  return null;
}

export function createInstance(type: string, rect: Rect): WidgetInstance {
  const def = widgetRegistry.get(type);
  return { id: uid(), type, ...rect, settings: def ? defaultSettings(def) : {} };
}

function inst(type: string, x: number, y: number, w: number, h: number, settings: Record<string, unknown> = {}): WidgetInstance {
  const base = createInstance(type, { x, y, w, h });
  return { ...base, settings: { ...base.settings, ...settings } };
}

export function defaultConfig(): AppConfig {
  return {
    version: 1,
    theme: { accent: "#a9c4ff", background: "#07090c" },
    display: { monitor: null, hideTaskbar: true, keepFocus: true, softDim: 0 },
    night: { enabled: false, from: "23:00", to: "07:00", mode: "clock", level: 75, backlight: false, backlightLevel: 10 },
    updates: { auto: true },
    soundboard: defaultSoundboard(),
    pages: [
      {
        id: uid(),
        name: "Principal",
        widgets: [
          inst("clock", 0, 0, 4, 2),
          inst("weather", 0, 2, 4, 2),
          inst("system", 4, 0, 4, 4),
          inst("media", 8, 0, 5, 4),
          inst("shortcuts", 13, 0, 3, 4),
        ],
      },
      {
        id: uid(),
        name: "Web",
        widgets: [inst("clock", 0, 0, 3, 4, { showSeconds: true }), inst("web", 3, 0, 13, 4)],
      },
    ],
  };
}

/** Voile logiciel : jamais au point de rendre l'écran illisible. */
export const MAX_SOFT_DIM = 85;
export const clampDim = (v: unknown) => Math.round(Math.max(0, Math.min(MAX_SOFT_DIM, Number(v) || 0)));

/** Nettoie une configuration chargée depuis le disque (widgets inconnus, positions invalides). */
export function sanitizeConfig(raw: unknown): AppConfig {
  const base = defaultConfig();
  if (!raw || typeof raw !== "object") return base;
  const c = raw as Partial<AppConfig>;
  const pages = Array.isArray(c.pages) && c.pages.length
    ? c.pages.map((p) => ({
        id: p.id || uid(),
        name: p.name || "Page",
        widgets: (p.widgets ?? []).filter((w) => fitsGrid(w)).map((w) => ({ ...w, settings: w.settings ?? {} })),
        ...(p.kind === "streamdeck" ? { kind: "streamdeck" as const } : {}),
        ...(p.auto ? { auto: { apps: Array.isArray(p.auto.apps) ? p.auto.apps.map(String) : [], fullscreen: !!p.auto.fullscreen } } : {}),
      }))
    : base.pages;
  const theme = { ...base.theme, ...(c.theme ?? {}) };
  // Migration : anciennes couleurs par défaut (avant la direction « Épure »).
  if (theme.accent === "#38bdf8") theme.accent = base.theme.accent;
  if (theme.background === "#07090d") theme.background = base.theme.background;
  return {
    version: 1,
    theme,
    display: { ...base.display, ...(c.display ?? {}), softDim: clampDim((c.display as { softDim?: unknown } | undefined)?.softDim) },
    night: { ...base.night, ...(c.night ?? {}) },
    updates: { auto: c.updates?.auto !== false },
    soundboard: sanitizeSoundboard(c.soundboard),
    pages,
  };
}

/**
 * Déplace (ou copie) un widget vers une autre page, à la première place libre
 * (sa taille, sinon sa taille minimale). Renvoie null s'il n'y a pas la place.
 */
export function moveWidget(pages: Page[], fromId: string, widgetId: string, toId: string, copy: boolean, minSize?: { w: number; h: number }): Page[] | null {
  const from = pages.find((p) => p.id === fromId);
  const to = pages.find((p) => p.id === toId);
  const w = from?.widgets.find((x) => x.id === widgetId);
  if (!from || !to || !w || from.id === to.id) return null;
  const spot = findFreeSpot(to, w.w, w.h) ?? (minSize ? findFreeSpot(to, minSize.w, minSize.h) : null);
  if (!spot) return null;
  const moved: WidgetInstance = { ...w, ...spot, id: copy ? uid() : w.id, settings: structuredClone(w.settings) };
  return pages.map((p) => {
    if (p.id === to.id) return { ...p, widgets: [...p.widgets, moved] };
    if (p.id === from.id && !copy) return { ...p, widgets: p.widgets.filter((x) => x.id !== w.id) };
    return p;
  });
}
