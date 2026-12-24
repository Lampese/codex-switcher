import type { CSSProperties } from "react";
import "./quota.css";

export function QuotaTrack({ remaining }: { remaining: number }) {
  const tone = remaining <= 10 ? "sw-critical" : remaining <= 30 ? "sw-low" : "sw-normal";
  return (
    <span
      aria-hidden="true"
      className={`sw-track ${tone}`}
      style={{ "--remaining": `${Math.min(100, Math.max(0, remaining))}%` } as CSSProperties}
    />
  );
}
