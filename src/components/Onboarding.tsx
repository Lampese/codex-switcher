import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { ProviderTab } from "../types";
import { PROVIDER_LABELS, PROVIDER_TABS } from "../lib/providers";
import { rememberWelcome, type FirstLaunchChoice } from "../lib/onboarding";
import { ProviderCycle, providerIcons } from "./ProviderCycle";
import { SwitcherIcon } from "./SwitcherIcon";
import { WindowTitlebar } from "./WindowTitlebar";
import { DemoDashboard } from "./DemoDashboard";
import "./onboarding.css";

interface Props {
  replay?: ProviderTab;
  onFinish: (choice: FirstLaunchChoice) => void;
}

export default function Onboarding({ replay, onFinish }: Props) {
  const [provider, setProvider] = useState<ProviderTab>(replay ?? "codex");
  const [hideDetails, setHideDetails] = useState(false);
  const [demo, setDemo] = useState(!!replay);
  const dialog = useRef<HTMLDialogElement>(null);

  useLayoutEffect(() => {
    const node = dialog.current;
    if (!node) return;
    node.showModal();
    return () => node.close();
  }, []);
  useEffect(() => {
    if (!replay) rememberWelcome();
  }, [replay]);

  const finish = (add: boolean) => onFinish({ provider, hideDetails, add: add && provider !== "antigravity" });
  const primary = provider === "antigravity" ? "View Antigravity" : "Add account";
  const content = (
    <div className="switcher onboarding" data-provider-theme={provider}>
      <WindowTitlebar />
      {demo ? (
        <DemoDashboard
          provider={provider}
          cycle={<ProviderCycle active={provider} onSelect={setProvider} />}
          initiallyHidden={hideDetails}
          action={replay ? "Exit demo" : primary}
          onAction={() => finish(!replay)}
          onSkip={() => finish(false)}
          onExit={() => replay ? finish(false) : setDemo(false)}
          replay={!!replay}
        />
      ) : (
        <main className="welcome-stage">
          <section className="tour-panel welcome-card" aria-labelledby="welcome-title">
            <div className="switcher-mark"><SwitcherIcon name="switcher" /></div>
            <h1 id="welcome-title">Welcome to Switcher</h1>
            <p>Manage accounts and track usage in one place.</p>
            <h2 id="start-provider">Start with</h2>
            <div className="welcome-providers" role="group" aria-labelledby="start-provider">
              <span aria-hidden style={{ transform: "translateX(" + PROVIDER_TABS.indexOf(provider) * 100 + "%)" }} />
              {PROVIDER_TABS.map(tab => (
                <button key={tab} aria-pressed={tab === provider} onClick={() => setProvider(tab)}>
                  <img src={providerIcons[tab]} alt="" className={tab} />
                  {PROVIDER_LABELS[tab]}
                </button>
              ))}
            </div>
            <button className="welcome-privacy" role="switch" aria-checked={hideDetails}
              onClick={() => setHideDetails(!hideDetails)}>
              <SwitcherIcon name="privacy" />Hide account details
              <span className="tour-toggle" />
            </button>
            <div className="tour-buttons">
              <button onClick={() => setDemo(true)}>Explore first</button>
              <button className="sw-primary" onClick={() => finish(true)}>
                <SwitcherIcon name={provider === "antigravity" ? "chevron" : "plus"} />{primary}
              </button>
            </div>
            <button className="welcome-skip" onClick={() => finish(false)}>Skip onboarding</button>
          </section>
        </main>
      )}
    </div>
  );

  return replay ? (
    <dialog className="tour-replay" aria-label="Switcher demo" ref={dialog}
      onCancel={event => { event.preventDefault(); finish(false); }}>
      {content}
    </dialog>
  ) : content;
}
