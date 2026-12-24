import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type { NullDustApi, ScanProgress } from '../shared/types';
import { createMockApi } from './mock';

/** Progress event emitted by the Rust backend (`nulldust:progress`). */
const PROGRESS_EVENT = 'nulldust:progress';

/** True when the UI runs in a plain browser (`npm run demo`) instead of inside the Tauri app. */
export const isDemo = !isTauri();

/** Tauri rejects a command with the plain error value; the UI always expects an `Error` instance. */
function cleanMessage(e: unknown): string {
  const raw = e instanceof Error ? e.message : typeof e === 'string' ? e : String(e ?? '');
  return raw.replace(/^Error invoking remote method '[^']*':\s*(?:[A-Za-z]*Error:\s*)?/, '');
}

async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(command, args);
  } catch (e) {
    throw new Error(cleanMessage(e));
  }
}

/** One wrapper per `NullDustApi` method; the Rust commands live in `src-tauri/src/lib.rs`. */
const tauriApi: NullDustApi = {
  system: () => call('system'),
  disk: () => call('disk'),
  disks: () => call('disks'),
  fileIcons: (paths) => call('file_icons', { paths }),
  scanJunk: () => call('scan_junk'),
  cleanJunk: (ids) => call('clean_junk', { ids }),
  scanSpaces: (root) => call('scan_spaces', { root: root ?? null }),
  scanLargeFiles: (minBytes) => call('scan_large_files', { minBytes }),
  scanDuplicates: () => call('scan_duplicates'),
  trashPaths: (paths) => call('trash_paths', { paths }),
  revealPath: (path) => call('reveal_path', { path }),
  startupItems: () => call('startup_items'),
  setStartupItem: (id, enabled) => call('set_startup_item', { id, enabled }),
  installedApps: () => call('installed_apps'),
  uninstallApp: (id) => call('uninstall_app', { id }),
  protection: () => call('protection'),
  getSettings: () => call('get_settings'),
  setSettings: (patch) => call('set_settings', { patch }),
  setApiKey: (provider, key) => call('set_api_key', { provider, key }),
  askAi: (question, context) => call('ask_ai', { question, context }),
  tipsProfile: () => call('tips_profile'),
  startTip: (req) => call('start_tip', { req }),
  sendFeedback: (payload) => call('send_feedback', { payload }),
  openExternal: (url) => call('open_external', { url }),
  onProgress(cb) {
    let unlisten: UnlistenFn | null = null;
    let stopped = false;
    listen<ScanProgress>(PROGRESS_EVENT, (event) => cb(event.payload))
      .then((fn) => {
        if (stopped) fn();
        else unlisten = fn;
      })
      .catch(() => {
        /* event bridge unavailable (plain browser) */
      });
    return () => {
      stopped = true;
      unlisten?.();
      unlisten = null;
    };
  },
};

/** The bridge to the Rust backend; in a plain browser it falls back to realistic demo data. */
export const api: NullDustApi = isDemo ? createMockApi() : tauriApi;
