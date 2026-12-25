import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { initializeLanguage, useLanguage } from "./i18n";
import "./App.css";

function LocalizedRoot() {
  useLanguage();
  return <App />;
}

void initializeLanguage().then(() => {
  ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
    <React.StrictMode>
      <LocalizedRoot />
    </React.StrictMode>
  );
});
