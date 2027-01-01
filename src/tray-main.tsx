import React from "react";
import ReactDOM from "react-dom/client";
import TrayMenu from "./TrayMenu";
import { syncThemeFromStorage } from "./lib/theme";
import { initializeLanguage, useLanguage } from "./i18n";
import { WebAuthGate } from "./components/WebAuthGate";
import { useClockFormat } from "./lib/clockFormat";
import { useDisplayTimeZone } from "./lib/displayTimeZone";
import "./App.css";

syncThemeFromStorage();

function LocalizedRoot() {
  useLanguage();
  useClockFormat();
  useDisplayTimeZone();
  return <WebAuthGate><TrayMenu /></WebAuthGate>;
}

void initializeLanguage().then(() => {
  ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
    <React.StrictMode>
      <LocalizedRoot />
    </React.StrictMode>
  );
});
