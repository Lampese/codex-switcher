import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./App.css";
import { syncThemeFromStorage } from "./lib/theme";

// Resolve the palette before mounting controls with color transitions.
syncThemeFromStorage();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
