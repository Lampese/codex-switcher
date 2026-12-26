import switcherLogo from "../assets/switcher.svg?no-inline";
import codex from "../assets/providers/codex-color.svg";
import claude from "../assets/providers/claudecode-color.svg";
import antigravity from "../assets/providers/antigravity-color.svg";

const providerIcons = { codex, claude, antigravity };

const paths = {
  privacy: "M3 3l18 18M10 5.3c5.4-1.1 9.2 2.4 12 6.7a18 18 0 0 1-3 3.8M6.3 6.3A18 18 0 0 0 2 12c4.6 7.2 9.6 8.5 15.4 5.4M9.9 9.9a3 3 0 0 0 4.2 4.2",
  tray: "M3 13l3-9h12l3 9v5a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2zM3 13h5l2 3h4l2-3h5",
  limits: "M4 18a10 10 0 1 1 16 0M12 14l5-6M11 15a1 1 0 1 0 2 0 1 1 0 1 0-2 0",
  tag: "M3 4h9l9 9-8 8-10-10zM7 8h.1",
  dock: "M4 4h16a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1ZM7 16h1m3.5 0h1m3.5 0h1",
  update: "M12 3v12m-5-5 5 5 5-5M4 15v4a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-4",
  power: "M12 2v10M6.5 5.7a9 9 0 1 0 11 0",
  minimize: "M3 4h18v16H3zM8 16h8",
  resume: "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0M10 8l6 4-6 4z",
  swap: "M3 7h17l-4-4M21 17H4l4 4",
  chats: "M4 3h13v12H9l-5 4zM10 18h6l4 3V8",
  clock: "M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0M12 6v6l4 2",
  moon: "M20.5 14.5A9 9 0 0 1 9.5 3.5a9 9 0 1 0 11 11Z",
  sun: "M17 12a5 5 0 1 1-10 0 5 5 0 1 1 10 0M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1 1m12 12 1 1M5 19l1-1M18 6l1-1",
  plus: "M12 5v14M5 12h14",
  settings: "M10 2h4l1 3 3 1 2-.3 2 3.4-2 2v2l2 2-2 3.4-3-.4-2 1-1 3h-4l-1-3-2-1-3 .4-2-3.4 2-2v-2l-2-2L4 5.7l3 .3 2-1zM16 12a4 4 0 1 1-8 0 4 4 0 1 1 8 0",
  chevron: "M9 5l7 7-7 7",
  dashboard: "M3 4h7v16H3zM14 4h7v6h-7zM14 14h7v6h-7z",
  view: "M4 8h9m4 0h3M4 16h3m4 0h9M17 8a2 2 0 1 1-4 0 2 2 0 1 1 4 0M11 16a2 2 0 1 1-4 0 2 2 0 1 1 4 0",
  grid: "M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7h-7zM14 14h7v7h-7z",
  list: "M3 6h2m4 0h12M3 12h2m4 0h12M3 18h2m4 0h12",
  pulse: "M2 12h5l3-9 4 18 3-9h5",
  check: "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0M8 12l3 3 5-6",
  alert: "M12 3 2 21h20L12 3ZM12 10v4m0 3v.2",
  refresh: "M20 11a8 8 0 1 0-2 6M20 4v7h-7",
  bolt: "M14 2 4 14h7l-1 8 10-12h-7z",
  trash: "M4 6h16M9 6V3h6v3m-9 0 1 15h10l1-15M10 10v7m4-7v7",
};

// Native options need text-only children, so reuse the same paths as CSS masks.
export function layoutIconStyle(name: "dashboard" | "grid" | "list") {
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="${paths[name]}"/></svg>`;
  return { "--layout-icon": `url("data:image/svg+xml,${encodeURIComponent(svg)}")` } as React.CSSProperties;
}

export function SwitcherIcon({ name }: { name: keyof typeof paths | "switcher" | keyof typeof providerIcons }) {
  if (name === "codex" || name === "claude" || name === "antigravity") {
    return <img alt="" className="settings-provider" src={providerIcons[name]} />;
  }
  if (name === "switcher") {
    return (
      <svg aria-hidden="true" viewBox="160 160 704 704">
        <use href={switcherLogo + "#mark"} />
      </svg>
    );
  }

  return (
    <svg aria-hidden="true" width="17" height="17" viewBox="0 0 24 24" fill="none"
      stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round">
      <path d={paths[name]} />
    </svg>
  );
}
