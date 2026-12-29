/** Whether a key belongs in a text field. A checkbox that has the focus doesn't need any letters. */
export const isTyping = (e: KeyboardEvent) => e.target instanceof HTMLInputElement && e.target.type === "text";

type Child = Node | string | null | false;
type Action = (event: never) => void;
type Props = Record<string, string | boolean | number | null | Action>;

/** What elements do, by the name of the event. Null when that's nothing any more. */
const actions = new WeakMap<Element, Map<string, Action | null>>();

/** Builds an element. Text is always set as text, so data can never become markup. */
export function h<K extends keyof HTMLElementTagNameMap>(tag: K, props: Props = {}, ...children: Child[]): HTMLElementTagNameMap[K] {
  const element = document.createElement(tag);
  for (const [name, value] of Object.entries(props)) {
    if (value === null || value === false) continue;
    if (typeof value === "function") act(element, name.slice(2).toLowerCase(), value);
    else element.setAttribute(name, value === true ? "" : String(value));
  }
  element.append(...children.filter((c): c is Node | string => c !== null && c !== false));
  return element;
}

function act(element: Element, name: string, action: Action): void {
  const own = actions.get(element) ?? new Map<string, Action | null>();
  if (!own.has(name)) element.addEventListener(name, (event) => own.get(name)?.(event as never));
  actions.set(element, own.set(name, action));
}

/** Two elements can look the same and be about something else. From now on, the old one does what the new one would. */
export function takeOver(old: Element, now: Element): void {
  const [before, after] = [old, now].map((root) => [root, ...root.querySelectorAll("*")]) as [Element[], Element[]];
  after.forEach((element, i) => {
    // The very same element can come back, and then it already does what it should.
    if (before[i] === element) return;
    const [own, next] = [actions.get(before[i]!), actions.get(element)];
    for (const name of own?.keys() ?? []) own!.set(name, null);
    next?.forEach((action, name) => action && act(before[i]!, name, action));
  });
}
