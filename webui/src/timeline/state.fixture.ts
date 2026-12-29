import { createInitialState } from "./state";

export function createTestState() {
  return createInitialState({
    kind: "dark",
    isLight: false,
    isHighContrast: false,
    bg: "#181a1f",
    plotBg: "#14161a",
    axisStroke: "#dcdfe4",
    gridMajor: "#2a2f3a",
    gridMinor: "#20242c",
    tickStroke: "#8b929e",
    crosshair: "#6c7583",
    sampleCursor: "#fcc419",
    pinColor: "#4dabf7",
    cursorA: "#4dabf7",
    cursorB: "#ff8787",
    cursorSpanFill: "rgba(77,171,247,0.1)",
    hoverBoxBg: "#20232a",
    hoverBoxBorder: "#3e4451",
    hoverBoxText: "#dcdfe4",
    haltFill: "rgba(255,107,107,0.15)",
    haltStroke: "#ff6b6b",
    faultColor: "#ff6b6b",
    resetColor: "#ffd43b",
    reloadColor: "#51cf66",
    samplingColor: "#4dabf7",
    selectionFill: "rgba(77,171,247,0.15)",
    selectionStroke: "#4dabf7",
    badgeText: "#ffffff",
    palette: ["#4dabf7", "#51cf66", "#ff8787"],
  });
}
