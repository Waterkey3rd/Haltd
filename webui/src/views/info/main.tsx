import "./info.css";
import { render } from "preact";
import { ThemeManager } from "../../theme";
import { InfoApp } from "./InfoApp";
import { createInfoTransport } from "./transport";

const transport = createInfoTransport();
if (transport.isStandalone) {
  new ThemeManager();
}
const root = document.getElementById("app");
if (root) {
  render(<InfoApp transport={transport} />, root);
}
