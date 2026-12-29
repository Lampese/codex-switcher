import React from "react";
import ReactDOM from "react-dom/client";
import TrayMenu from "./TrayMenu";
import { syncThemeFromStorage } from "./lib/theme";
import { WebAuthGate } from "./components/WebAuthGate";
import "./App.css";

syncThemeFromStorage();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <WebAuthGate>
      <TrayMenu />
    </WebAuthGate>
  </React.StrictMode>
);
