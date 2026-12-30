import "../style.css";
import { h, render } from "preact";
import { TimelineStore } from "./store";
import { WorkbenchApp } from "./ui/WorkbenchApp";

const root = document.getElementById("app") ?? document.body;
const store = new TimelineStore();
render(h(WorkbenchApp, { store }), root);
