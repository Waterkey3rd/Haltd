import "./liveWatch.css";
import { render } from "preact";
import { ThemeManager } from "../../theme";
import { LiveWatchApp } from "./LiveWatchApp";
import { createWatchTransport } from "./transport";

const transport = createWatchTransport();
if (transport.isStandalone) {
  new ThemeManager();
}
const root = document.getElementById("app");
if (root) {
  render(<LiveWatchApp transport={transport} />, root);
}
