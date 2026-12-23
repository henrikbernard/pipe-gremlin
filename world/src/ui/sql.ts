import { h } from "./dom";

const WORDS = new Set("select from where join left right inner outer full cross on using group by order having limit offset with as and or not in is null case when then else end union all distinct over partition between like ilike cast create replace table view insert into values exists qualify window rows range preceding following current row asc desc nulls first last true false interval lateral filter semi anti pivot unpivot except intersect recursive".split(" "));

const PYTHON = new Set("False None True and as assert async await break class continue def del elif else except finally for from global if import in is lambda match nonlocal not or pass raise return try while with yield".split(" "));

/** Splits Python into coloured pieces. */
export function highlightPython(text: string): HTMLElement {
  const pattern = /(#[^\n]*)|((?:\b[rbfuRBFU]{1,2})?(?:"""[\s\S]*?"""|'''[\s\S]*?'''|"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'))|(\b\d[\d_]*(?:\.\d+)?\b)|([A-Za-z_]\w*)/g;
  return colour(text, pattern, ([, comment, string, number, word]) =>
    comment ? "comment" : string ? "string" : number ? "number" : word && PYTHON.has(word) ? "word" : "");
}

/** Splits SQL and Jinja into coloured pieces. */
export function highlight(sql: string): HTMLElement {
  const pattern = /(--[^\n]*|\/\*[\s\S]*?\*\/|\{#[\s\S]*?#\})|(\{\{[\s\S]*?\}\}|\{%[\s\S]*?%\})|('(?:[^']|'')*')|("(?:[^"]|"")*")|(\b\d+(?:\.\d+)?\b)|([A-Za-z_]\w*)/g;
  return colour(sql, pattern, ([, comment, jinja, string, , number, word]) =>
    comment ? "comment" : jinja ? "jinja" : string ? "string" : number ? "number" : word && WORDS.has(word.toLowerCase()) ? "word" : "");
}

function colour(text: string, pattern: RegExp, kindOf: (match: RegExpExecArray) => string): HTMLElement {
  const code = h("code");
  let end = 0;
  for (const match of text.matchAll(pattern)) {
    code.append(text.slice(end, match.index));
    const kind = kindOf(match);
    code.append(kind ? h("span", { class: `sql-${kind}` }, match[0]) : match[0]);
    end = match.index + match[0].length;
  }
  code.append(text.slice(end));
  return code;
}
