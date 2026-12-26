import { useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import type { ProviderTab } from "../types";
import { dayKey } from "../lib/usageFormat";
import { UsageChart } from "./AccountUsageStats";
import { QuotaTrack } from "./QuotaTrack";
import { SwitcherIcon } from "./SwitcherIcon";

const samples = [
  { name: "Northwind", session: 79, weekly: 24 },
  { name: "Personal", session: 48, weekly: 80 },
  { name: "Studio", session: 96, weekly: 61 },
  { name: "Sandbox", session: 12, weekly: 42 },
];

const steps = [
  [".provider-cycle", "Switch providers", "Use this button to cycle through Codex, Claude and Antigravity. Each has its own accounts and theme."],
  [".dash-entry[data-open=true]", "Read your limits", "Expand an account to see what’s left. The green dot marks the active account."],
  [".dash-stats", "Compare usage", "Select a day to see its token count. Compare adds a marker for the same day last week. Token history is available for ChatGPT accounts."],
  [".dash-controls", "Set up automation", "Schedule warm-ups here. Codex can also switch accounts when quota runs low. Real warm-ups can use quota."],
  [".demo-tools", "Make it yours", "Use the eye to hide account details. Open Settings to replay this tour. You’ll find model routing diagnostics in the Codex view."],
] as const;

interface DemoProps {
  provider: ProviderTab;
  cycle: ReactNode;
  initiallyHidden: boolean;
  action: string;
  replay: boolean;
  onAction: () => void;
  onSkip: () => void;
  onExit: () => void;
}

// No account hooks, backend calls or saved preferences belong in the demo.
export function DemoDashboard({ provider, cycle, initiallyHidden, action, replay, onAction, onSkip, onExit }: DemoProps) {
  const [step, setStep] = useState<number | null>(0);
  const [hidden, setHidden] = useState(initiallyHidden);
  const [selected, setSelected] = useState(0);
  const [active, setActive] = useState(0);
  const [auto, setAuto] = useState(false);
  const [autoSwitch, setAutoSwitch] = useState(false);
  const [timed, setTimed] = useState(false);
  const [message, setMessage] = useState("");
  const board = useRef<HTMLDivElement>(null);
  const guide = useRef<HTMLDivElement>(null);
  const spot = useRef<HTMLDivElement>(null);
  const index = provider === "antigravity" ? 0 : selected;
  const stats = useMemo(() => ({
    available: true, error: null,
    daily: Array.from({ length: 60 }, (_, i) => ({
      date: dayKey(i),
      tokens: 1000 * ([57, 69, 64, 24, 45, 76, 51, 64, 79, 78, 55, 36, 88, 65][i % 14] + index * 3),
    })),
  }), [index]);

  useLayoutEffect(() => {
    const view = board.current;
    const card = guide.current;
    const frame = spot.current;
    if (!view || !card || !frame || step === null) return;
    const target = view.querySelector<HTMLElement>(steps[step][0]);
    if (!target) return;
    target.scrollIntoView({ block: "nearest" });
    const align = () => {
      const r = target.getBoundingClientRect();
      const w = card.offsetWidth, h = card.offsetHeight;
      const right = innerWidth - r.right > w + 30;
      const left = r.left > w + 30;
      const x = right ? r.right + 18 : left ? r.left - w - 18 : (innerWidth - w) / 2;
      const y = right || left ? r.top + (r.height - h) / 2
        : innerHeight - r.bottom > h + 26 ? r.bottom + 18 : r.top - h - 18;
      // Trace the actual border, including fractional coordinates at non-integer DPI.
      Object.assign(frame.style, {
        left: r.left + "px", top: r.top + "px",
        width: r.width + "px", height: r.height + "px",
        borderRadius: getComputedStyle(target).borderRadius,
      });
      card.style.left = Math.max(12, Math.min(x, innerWidth - w - 12)) + "px";
      card.style.top = Math.max(36, Math.min(y, innerHeight - h - 12)) + "px";
    };
    align();
    const observer = new ResizeObserver(align);
    observer.observe(target);
    observer.observe(card);
    observer.observe(view);
    window.addEventListener("resize", align);
    window.addEventListener("scroll", align, true);
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", align);
      window.removeEventListener("scroll", align, true);
      // The centered completion dialog reuses the last tooltip's DOM node.
      card.style.removeProperty("left");
      card.style.removeProperty("top");
    };
  }, [step]);

  useLayoutEffect(() => {
    if (step === null && !message) board.current?.querySelector<HTMLButtonElement>(".provider-cycle")?.focus({ preventScroll: true });
    else guide.current?.querySelector<HTMLButtonElement>(".sw-primary")?.focus({ preventScroll: true });
  }, [step, message]);

  const closeGuide = () => { setStep(null); setMessage(""); };
  const restart = () => { setMessage(""); setStep(0); };
  const inTour = step !== null && step < steps.length;
  const complete = step === steps.length;
  const settings = message === "Settings";
  return (
    <div className="demo-stage" onKeyDown={event => {
      if (event.key === "Escape") {
        event.preventDefault();
        if (step !== null) onSkip();
        else if (message) closeGuide();
        else onExit();
      }
      if (inTour && event.key === "ArrowRight") setStep(step + 1);
      if (inTour && event.key === "ArrowLeft") setStep(Math.max(0, step - 1));
    }}>
      <div className="demo-board sw-shell" ref={board} inert={step !== null || !!message}>
        <header className="demo-top">
          <div className="demo-brand"><span className="switcher-mark"><SwitcherIcon name="switcher" /></span>Switcher</div>
          {cycle}
          <div className="demo-tools">
            <button aria-label="Hide account details" aria-pressed={hidden} onClick={() => setHidden(!hidden)}><SwitcherIcon name="privacy" /></button>
            <button aria-label="Demo settings" onClick={() => setMessage("Settings")}><SwitcherIcon name="settings" /></button>
          </div>
        </header>
        <div className="dash-title">
          <h2>Accounts <span className="dash-count">{provider === "antigravity" ? 1 : samples.length}</span></h2>
          <div className="demo-links">
            {provider === "codex" && <button className="dash-diagnostics" onClick={() => setMessage("Diagnostics")}><SwitcherIcon name="pulse" />Diagnostics</button>}
            <button className="sw-primary" onClick={onAction}>{action}</button>
          </div>
        </div>
        <div className="dash-board">
          <aside className="dash-overview">
            <div className="dash-stats"><UsageChart stats={stats} enabled onManage={() => setMessage("Account details")} /></div>
            <div className="dash-controls">
              <button className="demo-auto" role="switch" aria-checked={auto} onClick={() => setAuto(!auto)}>
                <SwitcherIcon name="bolt" />Auto warm-up<span className="tour-toggle" />
              </button>
              <div className="control-actions">
                <button onClick={() => setMessage("Warm-up preview")}><SwitcherIcon name="bolt" />Warm up all</button>
                <button onClick={() => setTimed(!timed)}><SwitcherIcon name="clock" />Timed: {timed ? "on" : "off"}</button>
              </div>
              <div><button onClick={() => setMessage("Usage refreshed")}><SwitcherIcon name="refresh" />Refresh all usage</button></div>
            </div>
          </aside>
          <div className="dash-accounts"><div className="dash-stack">
            {samples.slice(0, provider === "antigravity" ? 1 : samples.length).map((sample, i) => (
              <article key={sample.name} className="dash-entry" data-open={i === index}>
                <button className="dash-head" aria-expanded={i === index} onClick={() => setSelected(i)}>
                  <SwitcherIcon name="chevron" />
                  <span className="dash-avatar">{hidden ? "••" : sample.name.slice(0, 2).toUpperCase()}</span>
                  <span className="dash-who">
                    <b>{hidden ? "Account " + (i + 1) : sample.name}</b>
                    <small>{hidden ? "••••••" : sample.name.toLowerCase() + "@example.com"}</small>
                  </span>
                  {i === active || provider === "antigravity" ? <span className="dash-active">Active</span> : <span className="dash-plan">Pro</span>}
                </button>
                {i === index && <div className="dash-inside">
                  {[sample.session, sample.weekly].map((value, j) => (
                    <div className="sw-meter" key={j}>
                      <div><span>{j ? "Weekly" : "5h limit"}</span><b>{value}% left</b></div>
                      <QuotaTrack remaining={value} />
                    </div>
                  ))}
                  <div className="dash-footer">
                    <button onClick={() => setMessage("Account details")}>Manage</button>
                    {i !== active && provider !== "antigravity" && <button onClick={() => setActive(i)}>Switch</button>}
                  </div>
                </div>}
              </article>
            ))}
          </div></div>
        </div>
        <footer className="demo-bottom">
          <span>Demo mode · Sample data only</span>
          <button onClick={restart}>Replay tour</button>
          {!replay && <button onClick={onExit}>Back to setup</button>}
          {!replay && step === null && <button onClick={onSkip}>Skip onboarding</button>}
        </footer>
      </div>
      {inTour && <div className="tour-spot" ref={spot} />}
      {(step !== null || message) && <div className={inTour ? "tour-overlay" : "tour-overlay centered"}>
        <div ref={guide} className="tour-panel tour-guide" role="dialog" aria-modal="true" aria-labelledby="tour-heading">
          {inTour && <div className="dash-split"><small>DEMO · {step + 1} OF {steps.length}</small><button onClick={onSkip}>Skip tour</button></div>}
          <h2 id="tour-heading">{inTour ? steps[step][1] : complete ? "You’re ready" : message}</h2>
          <p>{inTour ? steps[step][2] : complete ? "Explore the sample dashboard or leave the demo. Your accounts are unchanged."
            : settings ? "These preferences apply to the demo only."
            : message === "Diagnostics" ? "Model routing checks can use quota. They’re disabled in the demo."
            : message === "Account details" ? "This sample account resets in 1h 34m. No credentials are stored."
            : "Simulation complete. No requests were sent and no quota was used."}</p>
          {settings && <>
            <button className="welcome-privacy" role="switch" aria-checked={hidden} onClick={() => setHidden(!hidden)}>
              <SwitcherIcon name="privacy" />Hide account details<span className="tour-toggle" />
            </button>
            {provider === "codex" && (
              <button className="welcome-privacy" role="switch" aria-checked={autoSwitch} onClick={() => setAutoSwitch(!autoSwitch)}>
                <SwitcherIcon name="swap" />Auto-switch accounts<span className="tour-toggle" />
              </button>
            )}
          </>}
          <div className="tour-buttons">
            {inTour ? <>
              {step > 0 && <button onClick={() => setStep(step - 1)}>Back</button>}
              <button className="sw-primary" onClick={() => setStep(step + 1)}>{step === steps.length - 1 ? "Finish" : "Next"}</button>
            </> : complete ? <>
              <button onClick={closeGuide}>Keep exploring</button>
              <button className="sw-primary" onClick={onAction}>{action}</button>
            </> : <>
              {settings && <button onClick={restart}>Replay tour</button>}
              <button className="sw-primary" onClick={closeGuide}>Done</button>
            </>}
          </div>
          {!replay && complete && (
            <button className="welcome-skip" onClick={onSkip}>Skip onboarding</button>
          )}
        </div>
      </div>}
    </div>
  );
}
