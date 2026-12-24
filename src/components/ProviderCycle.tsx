import type { ProviderTab } from "../types";
import { PROVIDER_LABELS, PROVIDER_TABS } from "../lib/providers";
import codex from "../assets/providers/codex-color.svg";
import claude from "../assets/providers/claudecode-color.svg";
import antigravity from "../assets/providers/antigravity-color.svg";
import "./providers.css";

const icons = { codex, claude, antigravity };

export function ProviderCycle({ active, onSelect }: {
  active: ProviderTab;
  onSelect: (provider: ProviderTab) => void;
}) {
  const next = PROVIDER_TABS[(PROVIDER_TABS.indexOf(active) + 1) % PROVIDER_TABS.length];
  const hint = `Switch to ${PROVIDER_LABELS[next]}`;

  return (
    <button
      type="button"
      className="provider-cycle"
      title={hint}
      aria-label={`${PROVIDER_LABELS[active]} · ${hint}`}
      onClick={() => onSelect(next)}
    >
      <i aria-hidden="true"><span key={active} /></i>
      <img key={active} src={icons[active]} alt="" />
      <span aria-live="polite">{PROVIDER_LABELS[active]}</span>
      <svg aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor"
        strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
        <path d="M3 11a9 9 0 0 1 15-6l3 3m0-5v5h-5M21 13a9 9 0 0 1-15 6l-3-3m0 5v-5h5" />
      </svg>
    </button>
  );
}
