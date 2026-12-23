/** Whether a key belongs in a text field. A checkbox that has the focus doesn't need any letters. */
export const isTyping = (e: KeyboardEvent) => e.target instanceof HTMLInputElement && e.target.type === "text";

type Child = Node | string | null | false;
type Props = Record<string, string | boolean | number | null | ((event: never) => void)>;

/** Builds an element. Text is always set as text, so data can never become markup. */
export function h<K extends keyof HTMLElementTagNameMap>(tag: K, props: Props = {}, ...children: Child[]): HTMLElementTagNameMap[K] {
  const element = document.createElement(tag);
  for (const [name, value] of Object.entries(props)) {
    if (value === null || value === false) continue;
    if (typeof value === "function") element.addEventListener(name.slice(2).toLowerCase(), value as EventListener);
    else element.setAttribute(name, value === true ? "" : String(value));
  }
  element.append(...children.filter((c): c is Node | string => c !== null && c !== false));
  return element;
}
