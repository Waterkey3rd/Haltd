import type { I18nKey } from "../locales/dict";

export type ShortcutAction =
  | "toggleFollow"
  | "panLeftDiv"
  | "panRightDiv"
  | "panLeftScreen"
  | "panRightScreen"
  | "jumpStart"
  | "jumpEnd"
  | "zoomIn"
  | "zoomOut"
  | "fitAll"
  | "selectPrevTrack"
  | "selectNextTrack"
  | "deleteSelectedSignal"
  | "placeCursorA"
  | "placeCursorB"
  | "clearCursors"
  | "toggleHideSignal"
  | "toggleSoloSignal"
  | "autoScaleTrackY"
  | "focusExpr"
  | "openCommandPalette"
  | "toggleHelp"
  | "blurInput";

export interface KeyEventLike {
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
  isInputFocused: boolean;
}

export interface ShortcutHelpItem {
  keys: string;
  keysKey?: I18nKey;
  descriptionKey: I18nKey;
}

export const KEYBOARD_HELP: ShortcutHelpItem[] = [
  { keys: "Ctrl+K / ⌘K", descriptionKey: "tl.help.kbd.cmd" },
  { keys: "Space", descriptionKey: "tl.help.kbd.space" },
  { keys: "← / →", descriptionKey: "tl.help.kbd.panDiv" },
  { keys: "Ctrl+← / Ctrl+→", descriptionKey: "tl.help.kbd.panScreen" },
  { keys: "Home / End", descriptionKey: "tl.help.kbd.homeEnd" },
  { keys: "+ / -", descriptionKey: "tl.help.kbd.zoom" },
  { keys: "Ctrl+0", descriptionKey: "tl.help.kbd.fit" },
  { keys: "↑ / ↓", descriptionKey: "tl.help.kbd.track" },
  { keys: "Del", descriptionKey: "tl.help.kbd.del" },
  { keys: "A / B", descriptionKey: "tl.help.kbd.cursors" },
  { keys: "Esc", descriptionKey: "tl.help.kbd.esc" },
  { keys: "H", descriptionKey: "tl.help.kbd.hide" },
  { keys: "S", descriptionKey: "tl.help.kbd.solo" },
  { keys: "Y", descriptionKey: "tl.help.kbd.autoY" },
  { keys: "/", descriptionKey: "tl.help.kbd.focusExpr" },
  { keys: "?", descriptionKey: "tl.help.kbd.help" },
];

export const MOUSE_HELP: ShortcutHelpItem[] = [
  { keys: "Wheel", keysKey: "tl.help.mouse.wheelKey", descriptionKey: "tl.help.mouse.wheel" },
  {
    keys: "Shift + Wheel",
    keysKey: "tl.help.mouse.shiftWheelKey",
    descriptionKey: "tl.help.mouse.shiftWheel",
  },
  {
    keys: "Ctrl + Wheel",
    keysKey: "tl.help.mouse.ctrlWheelKey",
    descriptionKey: "tl.help.mouse.ctrlWheel",
  },
  {
    keys: "Left / Middle Drag",
    keysKey: "tl.help.mouse.dragKey",
    descriptionKey: "tl.help.mouse.drag",
  },
  {
    keys: "Shift + Left Drag",
    keysKey: "tl.help.mouse.shiftDragKey",
    descriptionKey: "tl.help.mouse.shiftDrag",
  },
  {
    keys: "Ctrl + Left Drag",
    keysKey: "tl.help.mouse.ctrlDragKey",
    descriptionKey: "tl.help.mouse.ctrlDrag",
  },
  {
    keys: "Click / Double-Click",
    keysKey: "tl.help.mouse.clickKey",
    descriptionKey: "tl.help.mouse.click",
  },
  {
    keys: "Drag S / A / B / Pin",
    keysKey: "tl.help.mouse.dragHandleKey",
    descriptionKey: "tl.help.mouse.dragHandle",
  },
  {
    keys: "Right-Click",
    keysKey: "tl.help.mouse.rightClickKey",
    descriptionKey: "tl.help.mouse.rightClick",
  },
  {
    keys: "Drag Legend Item",
    keysKey: "tl.help.mouse.dragLegendKey",
    descriptionKey: "tl.help.mouse.dragLegend",
  },
  {
    keys: "Drag Track Border",
    keysKey: "tl.help.mouse.dragBorderKey",
    descriptionKey: "tl.help.mouse.dragBorder",
  },
];

export function isInputElement(target: EventTarget | null): boolean {
  if (!target || typeof target !== "object") {
    return false;
  }
  const tag = (target as { tagName?: string }).tagName?.toUpperCase();
  return tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA";
}

export function resolveShortcut(ev: KeyEventLike): ShortcutAction | null {
  const ctrl = ev.ctrlKey || ev.metaKey;
  if (ctrl && !ev.altKey && (ev.key === "k" || ev.key === "K")) {
    return "openCommandPalette";
  }
  if (ev.isInputFocused) {
    return ev.key === "Escape" ? "blurInput" : null;
  }
  if (ev.altKey) {
    return null;
  }

  if (ctrl) {
    switch (ev.key) {
      case "ArrowLeft":
        return "panLeftScreen";
      case "ArrowRight":
        return "panRightScreen";
      case "0":
        return "fitAll";
      case "+":
      case "=":
        return "zoomIn";
      case "-":
      case "_":
        return "zoomOut";
      default:
        return null;
    }
  }

  switch (ev.key) {
    case " ":
      return "toggleFollow";
    case "ArrowLeft":
      return "panLeftDiv";
    case "ArrowRight":
      return "panRightDiv";
    case "Home":
      return "jumpStart";
    case "End":
      return "jumpEnd";
    case "+":
    case "=":
      return "zoomIn";
    case "-":
    case "_":
      return "zoomOut";
    case "ArrowUp":
      return "selectPrevTrack";
    case "ArrowDown":
      return "selectNextTrack";
    case "Delete":
    case "Backspace":
      return "deleteSelectedSignal";
    case "a":
    case "A":
      return "placeCursorA";
    case "b":
    case "B":
      return "placeCursorB";
    case "Escape":
      return "clearCursors";
    case "h":
    case "H":
      return "toggleHideSignal";
    case "s":
    case "S":
      return "toggleSoloSignal";
    case "y":
    case "Y":
      return "autoScaleTrackY";
    case "/":
      return "focusExpr";
    case "?":
      return "toggleHelp";
    default:
      return null;
  }
}
