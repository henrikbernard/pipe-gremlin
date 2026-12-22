import { h } from "./dom";

const WORDS = new Set("select from where join left right inner outer full cross on using group by order having limit offset with as and or not in is null case when then else end union all distinct over partition between like ilike cast create replace table view insert into values exists qualify window rows range preceding following current row asc desc nulls first last true false interval lateral filter semi anti pivot unpivot except intersect recursive".split(" "));

/** Splits SQL and Jinja into coloured pieces. */
export function highlight(sql: string): HTMLElement {
  const code = h("code");
  const pattern = /(--[^\n]*|\/\*[\s\S]*?\*\/|\{#[\s\S]*?#\})|(\{\{[\s\S]*?\}\}|\{%[\s\S]*?%\})|('(?:[^']|'')*')|("(?:[^"]|"")*")|(\b\d+(?:\.\d+)?\b)|([A-Za-z_]\w*)/g;
  let end = 0;
  for (const match of sql.matchAll(pattern)) {
    code.append(sql.slice(end, match.index));
    const [text, comment, jinja, string, , number, word] = match;
    const kind = comment ? "comment" : jinja ? "jinja" : string ? "string" : number ? "number" : word && WORDS.has(word.toLowerCase()) ? "word" : "";
    code.append(kind ? h("span", { class: `sql-${kind}` }, text) : text);
    end = match.index + text.length;
  }
  code.append(sql.slice(end));
  return code;
}
