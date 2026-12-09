import { api, openStream, type StreamStatus } from "./api";
import type { HostSummary, Me, MonarchEvent, Role, StreamMessage, Target } from "./types";
import { hostName } from "./format";

// ---------------------------------------------------------------- session

export const session = $state<{ me: Me | null; loading: boolean }>({ me: null, loading: true });

export async function refreshSession() {
  try {
    session.me = await api.me();
  } catch {
    session.me = { user: null, setup_required: false, version: "?", oidc: null, password_login: true };
  } finally {
    session.loading = false;
  }
}

const rank: Record<Role, number> = { collector: 0, viewer: 1, operator: 2, admin: 3 };
export function can(min: Role): boolean {
  const r = session.me?.user?.role;
  return !!r && rank[r] >= rank[min];
}

// ---------------------------------------------------------------- clock

export const clock = $state({ now: Date.now() / 1000 });
setInterval(() => (clock.now = Date.now() / 1000), 1000);

// ---------------------------------------------------------------- theme

export type Theme = "dark" | "light";
// The style is independent of dark/light mode. Simple remains the default;
// Monarch uses glass and gradients, while Character adds the lilac dashboard.
export type ThemeStyle = "monarch" | "simple" | "character" | "mmonit";
export const themeStyles: { id: ThemeStyle; label: string }[] = [
  { id: "simple", label: "Simple" },
  { id: "monarch", label: "Monarch" },
  { id: "character", label: "Character" },
  { id: "mmonit", label: "M/Monit" },
];
const isThemeStyle = (value: string | null): value is ThemeStyle =>
  themeStyles.some((style) => style.id === value);
function initialTheme(): Theme {
  try {
    return localStorage.getItem("monarch.theme") === "light" ? "light" : "dark";
  } catch {
    return "dark";
  }
}
function initialStyle(): ThemeStyle {
  try {
    const stored = localStorage.getItem("monarch.theme-style");
    return isThemeStyle(stored) ? stored : "simple";
  } catch {
    return "simple";
  }
}
export const theme = $state<{ value: Theme; style: ThemeStyle }>({ value: initialTheme(), style: initialStyle() });
function applyTheme(update: () => void) {
  const root = document.documentElement;
  root.classList.add("theme-switching");
  update();
  // Re-enable transitions once the new colors have been painted.
  requestAnimationFrame(() => requestAnimationFrame(() => root.classList.remove("theme-switching")));
  // Read back the page background so the browser chrome matches every style.
  document.querySelector('meta[name="theme-color"]')?.setAttribute("content", getComputedStyle(root).getPropertyValue("--mn-bg").trim());
}
export function setTheme(t: Theme) {
  theme.value = t;
  applyTheme(() => {
    document.documentElement.classList.remove("dark", "light");
    document.documentElement.classList.add(t);
  });
  try {
    localStorage.setItem("monarch.theme", t);
  } catch {
    /* private mode */
  }
}
export function setThemeStyle(s: ThemeStyle) {
  if (!isThemeStyle(s)) return;
  theme.style = s;
  applyTheme(() => (document.documentElement.dataset.style = s));
  try {
    localStorage.setItem("monarch.theme-style", s);
  } catch {
    /* private mode */
  }
}
export const toggleTheme = () => setTheme(theme.value === "dark" ? "light" : "dark");

// ---------------------------------------------------------------- toasts

export type ToastTone = "ok" | "bad" | "warn" | "info";
export interface Toast {
  id: number;
  tone: ToastTone;
  title: string;
  body?: string;
  href?: string;
}
export const toasts = $state<Toast[]>([]);
let toastSeq = 0;
export function toast(tone: ToastTone, title: string, body?: string, href?: string, ttl = 5000) {
  const id = ++toastSeq;
  toasts.push({ id, tone, title, body, href });
  if (toasts.length > 5) toasts.splice(0, toasts.length - 5);
  setTimeout(() => dismissToast(id), ttl);
}
export function dismissToast(id: number) {
  const i = toasts.findIndex((t) => t.id === id);
  if (i >= 0) toasts.splice(i, 1);
}
export function toastError(e: unknown, title = "Something went wrong") {
  toast("bad", title, e instanceof Error ? e.message : String(e));
}

// ---------------------------------------------------------------- confirm dialog

export interface ConfirmRequest {
  title: string;
  body?: string;
  confirm?: string;
  confirmIcon?: "start" | "stop" | "restart" | "monitor" | "unmonitor" | "remonitor" | "delete" | "reset";
  danger?: boolean;
  resolve: (ok: boolean) => void;
}
export const confirmState = $state<{ req: ConfirmRequest | null }>({ req: null });
export function confirm(opts: Omit<ConfirmRequest, "resolve">): Promise<boolean> {
  return new Promise((resolve) => {
    confirmState.req = { ...opts, resolve };
  });
}

// ---------------------------------------------------------------- fleet (live)

export const fleet = $state<{
  hosts: Record<number, HostSummary>;
  loaded: boolean;
  status: StreamStatus;
  loadError: boolean;
  /** Most recent events received live (newest first). */
  live: MonarchEvent[];
  /** Bumped on every live message so pages can react (e.g. refetch). */
  tick: number;
}>({ hosts: {}, loaded: false, status: "connecting", loadError: false, live: [], tick: 0 });

export const hostList = () =>
  Object.values(fleet.hosts).sort((a, b) => hostName(a).localeCompare(hostName(b), undefined, { numeric: true }));

export async function loadHosts() {
  try {
    const list = await api.hosts();
    const map: Record<number, HostSummary> = {};
    for (const h of list) map[h.id] = h;
    fleet.hosts = map;
    fleet.loaded = true;
    fleet.loadError = false;
  } catch (e) {
    fleet.loadError = true;
    toastError(e, "Failed to load hosts");
  }
}

const eventListeners = new Set<(e: MonarchEvent) => void>();
export function onLiveEvent(fn: (e: MonarchEvent) => void): () => void {
  eventListeners.add(fn);
  return () => eventListeners.delete(fn);
}

const targetListeners = new Set<(t: Target) => void>();
/** Subscribe to live connection (pull target) updates sent after each poll. */
export function onLiveTarget(fn: (t: Target) => void): () => void {
  targetListeners.add(fn);
  return () => targetListeners.delete(fn);
}

function handle(msg: StreamMessage) {
  switch (msg.type) {
    case "host":
      fleet.hosts[msg.host.id] = msg.host;
      break;
    case "host_removed":
      delete fleet.hosts[msg.id];
      break;
    case "event": {
      fleet.live.unshift(msg.event);
      if (fleet.live.length > 50) fleet.live.length = 50;
      const ev = msg.event;
      const ignored = ev.host_id != null && fleet.hosts[ev.host_id]?.ignored;
      if (!ignored && ev.state === "failed") {
        toast(
          "bad",
          `${ev.host ?? "Monarch"}${ev.service ? ` · ${ev.service}` : ""}`,
          ev.message,
          ev.host_id ? `/hosts/${ev.host_id}` : undefined,
          8000,
        );
      } else if (!ignored && ev.state === "succeeded" && ev.source === "monarch") {
        toast("ok", `${ev.host ?? "Monarch"}`, ev.message);
      }
      for (const fn of eventListeners) fn(ev);
      break;
    }
    case "target":
      for (const fn of targetListeners) fn(msg.target);
      return;
    case "ping":
      return;
  }
  fleet.tick++;
}

let closeStream: (() => void) | null = null;
export function startLive() {
  if (closeStream) return;
  loadHosts();
  closeStream = openStream(handle, (s) => {
    const prev = fleet.status;
    fleet.status = s;
    // Resync after a reconnect so we don't miss state changes.
    if (s === "live" && (prev !== "live" || fleet.loadError)) loadHosts();
  });
}
export function stopLive() {
  closeStream?.();
  closeStream = null;
  fleet.hosts = {};
  fleet.loaded = false;
  fleet.loadError = false;
  fleet.status = "connecting";
  fleet.live = [];
}

// ---------------------------------------------------------------- ui prefs

function loadBool(key: string, def: boolean): boolean {
  try {
    const v = localStorage.getItem(key);
    return v === null ? def : v === "1";
  } catch {
    return def;
  }
}
export const ui = $state({
  sidebarCollapsed: loadBool("monarch.sidebar", false),
  mobileNav: false,
  palette: false,
  addHost: false,
});
export function toggleSidebar() {
  ui.sidebarCollapsed = !ui.sidebarCollapsed;
  try {
    localStorage.setItem("monarch.sidebar", ui.sidebarCollapsed ? "1" : "0");
  } catch {
    /* ignore */
  }
}
