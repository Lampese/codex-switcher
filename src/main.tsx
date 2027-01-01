import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { initializeLanguage, useLanguage } from "./i18n";
import { WebAuthGate } from "./components/WebAuthGate";
import { useClockFormat } from "./lib/clockFormat";
import { useDisplayTimeZone } from "./lib/displayTimeZone";
import "./App.css";

function LocalizedRoot() {
  useLanguage();
  useClockFormat();
  useDisplayTimeZone();
  return <WebAuthGate><App /></WebAuthGate>;
}

void initializeLanguage().then(() => {
  ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
    <React.StrictMode>
      <LocalizedRoot />
    </React.StrictMode>
  );
});
