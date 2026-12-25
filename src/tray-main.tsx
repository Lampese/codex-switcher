import React from "react";
import ReactDOM from "react-dom/client";
import TrayMenu from "./TrayMenu";
import { syncThemeFromStorage } from "./lib/theme";
import { initializeLanguage, useLanguage } from "./i18n";
import "./App.css";

syncThemeFromStorage();

function LocalizedRoot() {
  useLanguage();
  return <TrayMenu />;
}

void initializeLanguage().then(() => {
  ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
    <React.StrictMode>
      <LocalizedRoot />
    </React.StrictMode>
  );
});
