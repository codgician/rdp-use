import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "@fontsource-variable/inter";
import "@fontsource-variable/jetbrains-mono";
import "dockview-react/dist/styles/dockview.css";
import App from "./App";
import "./generated/tokens.css";
import "./base.css";

const root = document.getElementById("root");
if (!root) throw new Error("Viewer root is missing");

createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
