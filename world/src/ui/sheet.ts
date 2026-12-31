// A panel about something other than a machine.
import { h } from "./dom";

export abstract class Sheet {
  readonly root: HTMLElement;
  protected readonly head = h("header", { class: "panel-head" });
  protected readonly body = h("div", { class: "panel-content", tabindex: "0" });
  protected readonly foot = h("footer", { class: "panel-foot" });

  constructor(label: string, private readonly whenClosed: () => void) {
    this.root = h("aside", { class: "panel sheet", "aria-label": label, tabindex: "-1", hidden: true }, this.head, this.body, this.foot);
  }

  get open(): boolean {
    return !this.root.hidden;
  }

  show(): void {
    this.root.hidden = false;
    this.draw();
    this.root.focus({ preventScroll: true });
  }

  close(): void {
    if (!this.open) return;
    this.root.hidden = true;
    this.whenClosed();
  }

  /** This is about something else now, so it starts at the top. */
  protected toTop(): void {
    this.root.scrollTop = this.body.scrollTop = 0;
  }

  protected title(kind: string, name: string): HTMLElement {
    return h("div", { class: "panel-title" },
      h("div", {}, h("p", { class: "kind" }, kind), h("h2", {}, name)),
      h("button", { class: "plain close", "aria-label": "Close", title: "Close (Esc)", onclick: () => this.close() }, "✕"),
    );
  }

  protected abstract draw(): void;
}
