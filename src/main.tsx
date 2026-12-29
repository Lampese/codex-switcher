import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { WebAuthGate } from "./components/WebAuthGate";
import "./App.css";

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <WebAuthGate>
      <App />
    </WebAuthGate>
  </React.StrictMode>
);
