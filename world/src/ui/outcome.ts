// What came of a try: the checks, the tables, and whatever uses the data.
import type { Rig } from "../api";
import { faultText, isGood, lightHead, lightStatus, lightText, NEWS_TEXT } from "../fix";
import { count } from "../flow";
import type { CargoList } from "./cargo";
import { h } from "./dom";
import { note } from "./parts";

export interface OutcomeEvents {
  onMachine(node: string): void;
  /** Shows where a problem starts. Without this, nobody can ask for that here. */
  onFollow?(id: string): void;
}

/** Everything that's different. `isStep` says whether it's still a good thing to do when something else keeps going wrong. */
export function outcome(rig: Rig, items: CargoList, events: OutcomeEvents, isStep = false): HTMLElement[] {
  const status = isGood(rig) ? "passed" : rig.verdict === "weaker" || isStep ? "warned" : "failed";
  const [first, ...rest] = rig.said;
  const parts = [
    first ? h("div", { class: "result", "data-status": status }, h("strong", {}, first), ...rest.map((line) => h("p", {}, line))) : null,
    ...rig.faults.map((fault) => h("section", { class: "check", "data-status": "failed" },
      h("div", { class: "check-line" }, h("span", { class: "dot" }), h("span", {}, fault.name), h("strong", {}, faultText(fault))),
      h("pre", { class: "message" }, fault.message),
      h("div", { class: "actions" }, h("button", { onclick: () => events.onMachine(fault.node) }, "Go to this machine")))),
    rig.lights.length ? h("h3", {}, "Checks") : null,
    ...rig.lights.map((light) => {
      const wrong = light.now?.status === "failed" || light.now?.stops;
      return h("section", { class: "check", "data-status": lightStatus(light) },
        h("div", { class: "check-line" }, h("span", { class: "dot" }), h("span", {}, light.name), h("strong", {}, lightHead(light))),
        h("p", {}, `${lightText(light)}.`),
        light.now?.status === "error" && light.now.message ? h("pre", { class: "message" }, light.now.message) : null,
        wrong && events.onFollow ? h("div", { class: "actions" }, h("button", { onclick: () => events.onFollow?.(light.check) }, "Find the cause")) : null);
    }),
    h("h3", {}, "Tables and views"),
    rig.items.length ? items.draw(rig.items, { attempt: rig.id }) : null,
    note(!rig.items.length ? "They all stay the same." : rig.same ? `${count(rig.same)} more ${rig.same === 1 ? "stays" : "stay"} the same.` : "That's all of them."),
    rig.outlets.length ? h("h3", {}, "Outside the project") : null,
    rig.outlets.length ? h("ul", { class: "lines" }, ...rig.outlets.map(({ name, news }) => h("li", {}, `${name} ${NEWS_TEXT[news]}`))) : null,
    rig.notes.length ? h("h3", {}, "Good to know") : null,
    rig.notes.length ? h("ul", { class: "lines" }, ...rig.notes.map((text) => h("li", {}, text))) : null,
  ];
  return parts.filter((part) => part !== null);
}
