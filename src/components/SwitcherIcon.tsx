import switcherLogo from "../assets/switcher.svg?no-inline";

const paths = {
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
  codex: "M9 6l-6 6 6 6M15 6l6 6-6 6",
  claude: "M12 2v20M2 12h20M5 5l14 14M5 19 19 5M3 8l18 8M8 21l8-18",
  antigravity: "M3 19 12 4l9 15-9-5z",
  refresh: "M20 11a8 8 0 1 0-2 6M20 4v7h-7",
  bolt: "M14 2 4 14h7l-1 8 10-12h-7z",
  trash: "M4 6h16M9 6V3h6v3m-9 0 1 15h10l1-15M10 10v7m4-7v7",
};

export function SwitcherIcon({ name }: { name: keyof typeof paths | "switcher" }) {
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
