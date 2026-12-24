import { useEffect, useState } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { isDemo } from '../api';
import { useStore } from '../state';

/** Caption buttons drawn by the page on Windows and Linux (macOS keeps its native traffic lights). */
function WindowControls() {
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    let alive = true;
    let unlisten: (() => void) | undefined;
    const sync = () => {
      getCurrentWindow()
        .isMaximized()
        .then((m) => {
          if (alive) setMaximized(m);
        })
        .catch(() => {});
    };
    sync();
    getCurrentWindow()
      .onResized(sync)
      .then((fn) => {
        if (alive) unlisten = fn;
        else fn();
      })
      .catch(() => {});
    return () => {
      alive = false;
      unlisten?.();
    };
  }, []);

  const minimize = () => {
    getCurrentWindow()
      .minimize()
      .catch(() => {});
  };
  const toggleMaximize = () => {
    getCurrentWindow()
      .toggleMaximize()
      .then(() => getCurrentWindow().isMaximized())
      .then(setMaximized)
      .catch(() => {});
  };
  const close = () => {
    getCurrentWindow()
      .close()
      .catch(() => {});
  };

  return (
    <div className="window-controls">
      <button type="button" className="win-btn" onClick={minimize} aria-label="Minimize" title="Minimize">
        <svg viewBox="0 0 10 10" aria-hidden="true">
          <path d="M0 5.5h10" />
        </svg>
      </button>
      <button
        type="button"
        className="win-btn"
        onClick={toggleMaximize}
        aria-label={maximized ? 'Restore' : 'Maximize'}
        title={maximized ? 'Restore' : 'Maximize'}
      >
        {maximized ? (
          <svg viewBox="0 0 10 10" aria-hidden="true">
            <path d="M2.5 2.5v-2h7v7h-2" />
            <rect x="0.5" y="2.5" width="7" height="7" />
          </svg>
        ) : (
          <svg viewBox="0 0 10 10" aria-hidden="true">
            <rect x="0.5" y="0.5" width="9" height="9" />
          </svg>
        )}
      </button>
      <button type="button" className="win-btn close" onClick={close} aria-label="Close" title="Close">
        <svg viewBox="0 0 10 10" aria-hidden="true">
          <path d="M0.5 0.5l9 9M9.5 0.5l-9 9" />
        </svg>
      </button>
    </div>
  );
}

/** Draggable window strip. Leaves room for macOS traffic lights or draws the Windows/Linux caption buttons. */
export function Titlebar() {
  const { system, scanning, cleaning, progress } = useStore();
  const platform =
    system?.platform === 'darwin' ? 'mac' : system?.platform === 'win32' ? 'win' : system?.platform === 'linux' ? 'linux' : '';
  const busy = scanning || cleaning;
  const customControls = !isDemo && (platform === 'win' || platform === 'linux');

  return (
    <div className={`titlebar ${platform}`} data-tauri-drag-region>
      {isDemo && (
        <span className="tag" data-tauri-drag-region>
          Demo data
        </span>
      )}
      <div className="grow" data-tauri-drag-region />
      {busy && (
        <span className="hint" data-tauri-drag-region>
          <span className="spinner" />
          {progress?.phase ?? (cleaning ? 'Cleaning…' : 'Scanning…')}
        </span>
      )}
      {customControls && <WindowControls />}
    </div>
  );
}
