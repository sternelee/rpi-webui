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
import "./ui-align.css";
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
