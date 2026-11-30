import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties, type PointerEvent as RPointerEvent } from "react";
import { bridge, isTauri } from "./bridge";
import { Grid } from "./core/Grid";
import { clampDim, createInstance, findFreeSpot, moveWidget, uid, type WidgetInstance } from "./core/layout";
import { useAppConfig } from "./core/store";
import { publish, subscribe } from "./core/sync";
import { AppSettings, Palette, WidgetSettings } from "./core/Panels";
import { Icon } from "./sdk/icons";
import { useRegistryVersion, widgetRegistry } from "./sdk/registry";
import { useNow, useShared } from "./sdk/hooks";
import type { Foreground } from "./bridge";
import { ThemeContext } from "./sdk/theme";
import { useUserWidgetsLoader } from "./core/userWidgets";
import { PageContext } from "./sdk/page";
import { edgeScreen, setScreenBrightness, SoftDimContext } from "./sdk/brightness";
import { SoundboardContext, useSoundboardApi, useSoundboardEngine } from "./sdk/soundboard";

/** Luminosité de l'Edge avant le mode nuit, à restaurer (gardée aussi si l'appli est fermée pendant la nuit). */
const NIGHT_KEY = "edge-studio:night-brightness";
const readNightSaved = (): { name: string; value: number } | null => {
  try {
    const raw = localStorage.getItem(NIGHT_KEY);
    return raw ? JSON.parse(raw) : null;
  } catch {
    return null;
  }
};
const writeNightSaved = (v: { name: string; value: number } | null) => {
  try {
    if (v) localStorage.setItem(NIGHT_KEY, JSON.stringify(v));
    else localStorage.removeItem(NIGHT_KEY);
  } catch {
    /* stockage indisponible */
  }
};

type Panel = { kind: "palette" } | { kind: "widget"; id: string } | { kind: "app" } | null;

export default function App() {
  const { config, setConfig, saveError } = useAppConfig();
  const [pageIndex, setPageIndex] = useState(0);
  const [editing, setEditing] = useState(false);
  const [panel, setPanel] = useState<Panel>(null);
  const [notice, setNotice] = useState<string | null>(null);
  useRegistryVersion();
  const reloadUserWidgets = useUserWidgetsLoader();

  useEffect(() => void (saveError && setNotice(saveError)), [saveError]);
  // Le Studio peut afficher une page sur l'Edge.
  useEffect(() => subscribe((m) => m.type === "page" && setPageIndex(m.index)), []);

  useEffect(() => {
    if (!notice) return;
    const t = window.setTimeout(() => setNotice(null), 3000);
    return () => window.clearTimeout(t);
  }, [notice]);

  const pages = config?.pages ?? [];
  const page = pages[Math.min(pageIndex, pages.length - 1)];

  const goTo = useCallback(
    (i: number) => {
      const n = Math.max(0, Math.min(pages.length - 1, i));
      setPageIndex(n);
      publish({ type: "page", index: n });
    },
    [pages.length],
  );

  const openStudio = () => {
    if (isTauri) void bridge.openStudio().catch((e) => setNotice(`Studio : ${e}`));
    else window.open(new URL("studio.html", document.baseURI).href, "_blank");
  };

  // Balayage horizontal pour changer de page (hors mode édition).
  const swipe = useRef<{ x: number; y: number; t: number } | null>(null);
  const onPointerDown = (e: RPointerEvent) => {
    if (!editing) swipe.current = { x: e.clientX, y: e.clientY, t: Date.now() };
  };
  const onPointerUp = (e: RPointerEvent) => {
    const s = swipe.current;
    swipe.current = null;
    if (!s) return;
    const dx = e.clientX - s.x;
    const dy = e.clientY - s.y;
    if (Math.abs(dx) > 140 && Math.abs(dx) > Math.abs(dy) * 2 && Date.now() - s.t < 800) goTo(pageIndex + (dx < 0 ? 1 : -1));
  };

  const updatePage = (widgets: WidgetInstance[]) => {
    if (!config || !page) return;
    setConfig({ ...config, pages: config.pages.map((p) => (p.id === page.id ? { ...p, widgets } : p)) });
  };

  const addWidget = (type: string) => {
    if (!config || !page) return;
    const def = widgetRegistry.get(type)!;
    const spot = findFreeSpot(page, def.defaultSize.w, def.defaultSize.h) ?? (def.minSize && findFreeSpot(page, def.minSize.w, def.minSize.h));
    if (!spot) {
      setNotice("Plus de place sur cette page : libère de l'espace ou ajoute une page.");
      return;
    }
    updatePage([...page.widgets, createInstance(type, spot)]);
    setPanel(null);
  };

  const addPage = () => {
    if (!config) return;
    const next = { ...config, pages: [...config.pages, { id: uid(), name: `Page ${config.pages.length + 1}`, widgets: [] }] };
    setConfig(next);
    setPageIndex(next.pages.length - 1);
  };

  const deletePage = () => {
    if (!config || config.pages.length <= 1 || !page) return;
    if (page.widgets.length && !window.confirm(`Supprimer la page « ${page.name} » et ses ${page.widgets.length} widgets ?`)) return;
    setConfig({ ...config, pages: config.pages.filter((p) => p.id !== page.id) });
    setPageIndex((i) => Math.max(0, i - 1));
  };

  const renamePage = () => {
    if (!config || !page) return;
    const name = window.prompt("Nom de la page", page.name);
    if (name?.trim()) setConfig({ ...config, pages: config.pages.map((p) => (p.id === page.id ? { ...p, name: name.trim() } : p)) });
  };

  // ---------- Page automatique selon l'appli au premier plan ----------
  const hasAuto = pages.some((p) => p.auto && (p.auto.apps.length || p.auto.fullscreen));
  const { value: fg } = useShared<Foreground | null>(`fg:${hasAuto}`, hasAuto ? bridge.foregroundApp : () => Promise.resolve(null), 1000);
  const auto = useRef<{ index: number; previous: number } | null>(null);
  useEffect(() => {
    if (!hasAuto || editing || !fg) return;
    const byApp = pages.findIndex((p) => p.auto?.apps.includes(fg.exe));
    const match = byApp >= 0 ? byApp : fg.fullscreen ? pages.findIndex((p) => p.auto?.fullscreen) : -1;
    if (match >= 0) {
      if (auto.current?.index !== match) {
        auto.current = { index: match, previous: auto.current?.previous ?? pageIndex };
        goTo(match);
      }
    } else if (auto.current) {
      // L'appli n'est plus au premier plan : retour à la page d'avant.
      goTo(auto.current.previous);
      auto.current = null;
    }
  }, [fg?.exe, fg?.fullscreen, hasAuto, editing]); // eslint-disable-line react-hooks/exhaustive-deps

  // ---------- Mode nuit ----------
  const now = useNow(30_000);
  const [wakeUntil, setWakeUntil] = useState(0);
  const night = config?.night;
  const minutes = (t: string) => {
    const [h, m] = t.split(":").map(Number);
    return (h || 0) * 60 + (m || 0);
  };
  const cur = now.getHours() * 60 + now.getMinutes();
  const inNight =
    !!night?.enabled &&
    !editing &&
    now.getTime() > wakeUntil &&
    (() => {
      const a = minutes(night.from);
      const b = minutes(night.to);
      return a <= b ? cur >= a && cur < b : cur >= a || cur < b;
    })();

  // Mode nuit : vrai rétroéclairage de l'Edge baissé (DDC/CI), puis rétabli au réveil ou à la fin de la nuit.
  const nightBacklight = inNight && !!night?.backlight;
  const nightLevel = night?.backlightLevel ?? 10;
  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const saved = readNightSaved();
        if (!nightBacklight) {
          if (saved) {
            writeNightSaved(null);
            await setScreenBrightness(saved.name, saved.value);
          }
          return;
        }
        const edge = edgeScreen(await bridge.brightnessList());
        if (cancelled || !edge?.supported) return;
        // Déjà en nuit (niveau modifié) : on garde la valeur d'origine.
        if (!saved) writeNightSaved({ name: edge.name, value: edge.value ?? 100 });
        await setScreenBrightness(edge.name, nightLevel);
      } catch (e) {
        console.error("[nuit] luminosité", e);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [nightBacklight, nightLevel]);

  // Toucher sans voler le focus ni la souris au jeu : actif hors mode édition (le clavier sert alors à taper).
  const keepFocus = (config?.display.keepFocus ?? true) && !editing && !panel;
  useEffect(() => {
    void bridge.touchGuard(keepFocus).catch((e) => console.error("[toucher]", e));
  }, [keepFocus]);
  useEffect(() => {
    if (!keepFocus) return;
    const end = (e: PointerEvent) => {
      if (e.pointerType === "touch") void bridge.cursorRestore().catch(() => {});
    };
    window.addEventListener("pointerup", end, true);
    window.addEventListener("pointercancel", end, true);
    return () => {
      window.removeEventListener("pointerup", end, true);
      window.removeEventListener("pointercancel", end, true);
    };
  }, [keepFocus]);

  // Soundboard : réglages transmis au moteur audio (seulement depuis l'Edge, toujours ouvert).
  useSoundboardEngine(config, setConfig);
  const soundboardApi = useSoundboardApi(config, setConfig);

  // Voile logiciel permanent (Edge sans DDC/CI).
  const softDim = config?.display.softDim ?? 0;
  const softApi = useMemo(
    () => ({ value: softDim, set: (v: number) => setConfig((c) => (c ? { ...c, display: { ...c.display, softDim: clampDim(v) } } : c)) }),
    [softDim, setConfig],
  );

  const style = useMemo(
    () => (config ? ({ "--accent": config.theme.accent, "--bg": config.theme.background } as CSSProperties) : undefined),
    [config?.theme.accent, config?.theme.background],
  );

  const pageNames = pages.map((p) => p.name).join("\u0000");
  const pageApi = useMemo(() => ({ index: pageIndex, count: pages.length, names: pageNames.split("\u0000"), goTo }), [pageIndex, pages.length, pageNames, goTo]);
  const theme = useMemo(() => config?.theme ?? { accent: "#a9c4ff", background: "#07090c" }, [config?.theme]);

  if (!config || !page) return <div className="boot">Edge Studio</div>;

  const editedWidget = panel?.kind === "widget" ? page.widgets.find((w) => w.id === panel.id) : undefined;

  return (
    <ThemeContext.Provider value={theme}>
    <PageContext.Provider value={pageApi}>
    <SoftDimContext.Provider value={softApi}>
    <SoundboardContext.Provider value={soundboardApi}>
      <div className="app" style={style} onPointerDown={onPointerDown} onPointerUp={onPointerUp}>
        <div className="pages" style={{ transform: `translateX(-${pageIndex * 100}%)` }}>
          {config.pages.map((p, i) => (
            <div className="page" key={p.id} aria-hidden={i !== pageIndex}>
              {Math.abs(i - pageIndex) <= 1 && (
                <Grid
                  page={p}
                  editing={editing && i === pageIndex}
                  onChange={updatePage}
                  onOpenSettings={(id) => setPanel({ kind: "widget", id })}
                  onLongPressEmpty={() => setEditing(true)}
                />
              )}
            </div>
          ))}
        </div>

        {pages.length > 1 && (
          <div className="dots">
            {pages.map((p, i) => (
              <button key={p.id} className={`dot ${i === pageIndex ? "is-active" : ""}`} onClick={() => goTo(i)} aria-label={p.name} />
            ))}
          </div>
        )}

        {editing ? (
          <div className="toolbar">
            <button className="tb-btn" onClick={() => goTo(pageIndex - 1)} disabled={pageIndex === 0} aria-label="Page précédente"><Icon name="chevronLeft" /></button>
            <button className="tb-btn tb-name" onClick={renamePage}>{page.name}</button>
            <button className="tb-btn" onClick={() => goTo(pageIndex + 1)} disabled={pageIndex === pages.length - 1} aria-label="Page suivante"><Icon name="chevronRight" /></button>
            <span className="tb-sep" />
            <button className="tb-btn" onClick={() => setPanel({ kind: "palette" })}><Icon name="plus" /> Widget</button>
            <button className="tb-btn" onClick={addPage}><Icon name="plus" /> Page</button>
            <button className="tb-btn" onClick={deletePage} disabled={pages.length <= 1}>Supprimer la page</button>
            <button className="tb-btn" onClick={() => setPanel({ kind: "app" })}>Réglages</button>
            <button className="tb-btn" onClick={openStudio}><Icon name="layers" /> Studio</button>
            <span className="tb-sep" />
            <button className="tb-btn tb-primary" onClick={() => setEditing(false)}>Terminé</button>
          </div>
        ) : (
          <button className="edit-fab" onClick={() => setEditing(true)} aria-label="Modifier la disposition"><Icon name="edit" /></button>
        )}

        {panel?.kind === "palette" && <Palette onPick={addWidget} onClose={() => setPanel(null)} onReload={() => void reloadUserWidgets(true)} />}
        {editedWidget && (
          <WidgetSettings
            page={page}
            pages={config.pages}
            onMove={(toId, copy) => {
              const def = widgetRegistry.get(editedWidget.type);
              const next = moveWidget(config.pages, page.id, editedWidget.id, toId, copy, def?.minSize);
              if (!next) return "Pas assez de place sur cette page.";
              setConfig({ ...config, pages: next });
              if (!copy) setPanel(null);
              return copy ? "Copié." : null;
            }}
            onLayout={updatePage}
            instance={editedWidget}
            onClose={() => setPanel(null)}
            onChange={(settings) => updatePage(page.widgets.map((w) => (w.id === editedWidget.id ? { ...w, settings } : w)))}
          />
        )}
        {panel?.kind === "app" && <AppSettings config={config} onChange={setConfig} onClose={() => setPanel(null)} />}
        {notice && <div className="toast">{notice}</div>}
        {softDim > 0 && <div className="soft-dim" style={{ background: `rgba(0, 0, 0, ${softDim / 100})` }} />}
        {inNight && night && (
          <div
            className={`night night-${night.mode}`}
            style={night.mode === "dim" ? { background: `rgba(0, 0, 0, ${Math.min(95, Math.max(10, night.level)) / 100})` } : undefined}
            onPointerDown={(e) => {
              e.stopPropagation();
              setWakeUntil(Date.now() + 5 * 60_000);
            }}
          >
            {night.mode === "clock" && (
              <div className="night-clock">
                <div className="night-time">{now.toLocaleTimeString("fr-FR", { hour: "2-digit", minute: "2-digit" })}</div>
                <div className="night-date">{now.toLocaleDateString("fr-FR", { weekday: "long", day: "numeric", month: "long" })}</div>
              </div>
            )}
          </div>
        )}
      </div>
    </SoundboardContext.Provider>
    </SoftDimContext.Provider>
    </PageContext.Provider>
    </ThemeContext.Provider>
  );
}
