import { useState, useCallback, useEffect } from "react";
import { getTauriWindow } from "../lib/tauriWindow";
import { isTauriRuntime } from "../lib/platform";
import { WindowResizeBorders } from "./WindowResizeBorders";

const isMacOs =
  typeof navigator !== "undefined" &&
  /(Mac|iPhone|iPod|iPad)/i.test(navigator.userAgent);

export function WindowTitlebar() {
  const [isWindowMaximized, setIsWindowMaximized] = useState(false);
  const handleTitlebarDrag = useCallback(
    (event: React.MouseEvent<HTMLDivElement>) => {
      if (!isTauriRuntime() || event.button !== 0) return;
      void getTauriWindow()?.startDragging();
    },
    []
  );

  const handleTitlebarDoubleClick = useCallback(() => {
    if (!isTauriRuntime()) return;
    void getTauriWindow()?.toggleMaximize();
  }, []);

  useEffect(() => {
    if (!isTauriRuntime() || isMacOs) return;

    const appWindow = getTauriWindow();
    if (!appWindow) return;

    let unlisten: (() => void) | undefined;
    let disposed = false;

    const syncMaximizedState = async () => {
      try {
        setIsWindowMaximized(await appWindow.isMaximized());
      } catch (err) {
        console.error("Failed to read window state:", err);
      }
    };

    void syncMaximizedState();

    appWindow
      .onResized(() => {
        void syncMaximizedState();
      })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch((err) => {
        console.error("Failed to watch window resize:", err);
      });

    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  return (
    <>
      <WindowResizeBorders isMaximized={isWindowMaximized} />
      <div className="sw-titlebar flex h-9 items-center bg-white px-3 dark:bg-gray-900">
        <div
          onMouseDown={handleTitlebarDrag}
          onDoubleClick={handleTitlebarDoubleClick}
          className={`h-full flex-1 select-none cursor-default ${isMacOs ? "ml-18 mr-2" : "mr-3"}`}
        />
        {isTauriRuntime() && !isMacOs && (
          <div className="flex items-center gap-1">
            <button
              onClick={() => {
                void getTauriWindow()?.minimize();
              }}
              className="flex h-8 w-8 items-center justify-center rounded-md text-gray-500 transition-colors hover:bg-gray-100 hover:text-gray-900 dark:text-gray-400 dark:hover:bg-gray-800 dark:hover:text-gray-100"
              title="Minimize"
            >
              <svg className="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor">
                <path d="M5 12h14" strokeWidth="2" strokeLinecap="round" />
              </svg>
            </button>
            <button
              onClick={() => {
                void getTauriWindow()?.toggleMaximize();
              }}
              className="flex h-8 w-8 items-center justify-center rounded-md text-gray-500 transition-colors hover:bg-gray-100 hover:text-gray-900 dark:text-gray-400 dark:hover:bg-gray-800 dark:hover:text-gray-100"
              title={isWindowMaximized ? "Restore" : "Maximize"}
            >
              {isWindowMaximized ? (
                <svg className="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor">
                  <path d="M9 9h10v10H9z" strokeWidth="2" />
                  <path d="M5 15V5h10" strokeWidth="2" strokeLinecap="round" />
                </svg>
              ) : (
                <svg className="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor">
                  <rect x="5" y="5" width="14" height="14" strokeWidth="2" />
                </svg>
              )}
            </button>
            <button
              onClick={() => {
                void getTauriWindow()?.close();
              }}
              className="flex h-8 w-8 items-center justify-center rounded-md text-gray-500 transition-colors hover:bg-red-500 hover:text-white dark:text-gray-400 dark:hover:bg-red-500 dark:hover:text-white"
              title="Close"
            >
              <svg className="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor">
                <path d="M6 6l12 12M18 6L6 18" strokeWidth="2" strokeLinecap="round" />
              </svg>
            </button>
          </div>
        )}
      </div>
    </>
  );
}
