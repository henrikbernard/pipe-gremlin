// Jump to any machine by typing part of its name.
import type { Project, States } from "../api";
import { healthOf, HEALTH_TEXT } from "../health";
import { h } from "./dom";
import { KIND_TEXT } from "./panel";

export class Finder {
  readonly root = h("dialog", { class: "finder", "aria-label": "Find a machine" });
  private readonly input = h("input", { type: "text", placeholder: "Find a machine", role: "combobox", "aria-expanded": "true", "aria-controls": "found", autocomplete: "off", spellcheck: "false" });
  private readonly list = h("ul", { id: "found", role: "listbox", "aria-label": "Machines" });
  private project: Project | null = null;
  private states: States = {};
  private found: string[] = [];
  private index = 0;

  constructor(private readonly onChoose: (id: string) => void) {
    this.root.append(this.input, this.list);
    this.input.addEventListener("input", () => {
      this.index = 0;
      this.draw();
    });
    this.input.addEventListener("keydown", (e) => {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        this.index = (this.index + (e.key === "ArrowDown" ? 1 : -1) + this.found.length) % Math.max(1, this.found.length);
        this.draw();
      } else if (e.key === "Enter") {
        e.preventDefault();
        this.choose(this.found[this.index]);
      }
    });
    this.root.addEventListener("click", (e) => {
      if (e.target === this.root) this.root.close();
    });
  }

  show(project: Project, states: States): void {
    this.project = project;
    this.states = states;
    this.input.value = "";
    this.index = 0;
    this.draw();
    this.root.showModal();
  }

  private choose(id: string | undefined): void {
    if (!id) return;
    this.root.close();
    this.onChoose(id);
  }

  private draw(): void {
    const wanted = this.input.value.trim().toLowerCase();
    const nodes = this.project!.nodes.filter((n) => `${n.name} ${n.tags.join(" ")} ${n.file ?? ""}`.toLowerCase().includes(wanted));
    nodes.sort((a, b) => Number(b.name.toLowerCase().startsWith(wanted)) - Number(a.name.toLowerCase().startsWith(wanted)));
    this.found = nodes.map((n) => n.id);
    this.list.replaceChildren(
      ...nodes.map((node, i) => {
        const health = healthOf(node, this.states[node.id]);
        const item = h("li", { role: "option", id: `found-${i}`, "aria-selected": String(i === this.index), "data-health": health, onclick: () => this.choose(node.id) },
          h("span", { class: "dot" }), h("span", { class: "found-name" }, node.name), h("span", { class: "found-kind" }, `${KIND_TEXT[node.kind]} · ${HEALTH_TEXT[health]}`));
        return item;
      }),
    );
    if (!nodes.length) this.list.append(h("li", { class: "nothing" }, "No machine has that name."));
    this.input.setAttribute("aria-activedescendant", nodes.length ? `found-${this.index}` : "");
    this.list.querySelector("[aria-selected=true]")?.scrollIntoView({ block: "nearest" });
  }
}
