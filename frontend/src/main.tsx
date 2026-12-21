import React from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import { installTouchFocusReset } from "./touchFocus";
import "./styles.css";
import "./workbench.css";
import "./desktop.css";
import "./ui-slim.css";
import "./composer-refinement.css";
import "./login.css";
import "./markdown.css";
import "./conversation-timeline.css";
import "./history-window.css";
import "./transcript-activity.css";
import "./freehand.css";
installTouchFocusReset();

// Track input modality so focus rings appear for keyboard navigation only,
// not after pointer clicks.
document.documentElement.dataset.focusModality = "keyboard";
window.addEventListener(
  "keydown",
  (event) => {
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    document.documentElement.dataset.focusModality = "keyboard";
  },
  true,
);
window.addEventListener(
  "pointerdown",
  () => {
    document.documentElement.dataset.focusModality = "pointer";
  },
  true,
);

createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);

// Register the offline shell worker in production builds only: the dev server
// and tests should never keep a cached shell across reloads.
if (import.meta.env.PROD && "serviceWorker" in navigator) {
  window.addEventListener("load", () => {
    void navigator.serviceWorker.register("/sw.js").catch(() => {
      /* PWA install remains available without the offline shell. */
    });
  });
}
