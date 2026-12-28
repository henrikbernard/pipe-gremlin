// Collects the licenses of everything in the program. They have to be in every download.
//
//     node download/licenses.mjs <folder for them>
//
// It reads those of the Rust crates from disk. The crate with DuckDB leaves out the ones of what DuckDB itself is made
// of, so it gets those from DuckDB's own repository.

import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { argv } from "node:process";
import { fileURLToPath } from "node:url";

const ROOT = fileURLToPath(new URL("..", import.meta.url));

const TARGETS = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "aarch64-apple-darwin", "x86_64-apple-darwin"];

/** All that these ask is that their text comes along. Look at a new one before you add it here. */
const FINE = "0BSD Apache-2.0 BSD-2-Clause BSD-3-Clause BSL-1.0 CC0-1.0 ISC LLVM-exception MIT MIT-0 Unicode-3.0 Unlicense Zlib".split(" ");

const run = (program, args) => execFileSync(program, args, { encoding: "utf8", maxBuffer: 2 ** 28, stdio: ["ignore", "pipe", "inherit"] });

/** Every crate that's in the program for at least one kind of computer. */
function crates() {
  const found = new Map();
  for (const target of TARGETS) {
    const args = ["metadata", "--locked", "--format-version=1", "--filter-platform", target, "--manifest-path", join(ROOT, "engine/Cargo.toml")];
    const { packages, resolve } = JSON.parse(run("cargo", args));
    const byId = new Map(packages.map((one) => [one.id, one]));
    const links = new Map(resolve.nodes.map((node) => [node.id, node.deps]));
    const seen = new Set();
    const todo = [resolve.root];
    while (todo.length) {
      const id = todo.pop();
      if (seen.has(id)) continue;
      seen.add(id);
      // Without a kind, it's not only for building or testing.
      todo.push(...links.get(id).filter((link) => link.dep_kinds.some(({ kind }) => kind === null)).map((link) => link.pkg));
      if (id !== resolve.root) found.set(id, byId.get(id));
    }
  }
  return [...found.values()].sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version));
}

/** Also the ones of what a crate has inside, such as C code of others. */
function texts(folder) {
  const isLicense = (name) => /^(licen[cs]es?|copying|copyright|notices?|unlicense)([-_.].*)?$/i.test(name) && !/\.(rs|c|cc|h|py|go|pl|js|json|toml|ya?ml)$/i.test(name);
  const files = readdirSync(folder, { recursive: true, withFileTypes: true }).filter((entry) => entry.isFile());
  const inside = (entry) => isLicense(entry.name) || /(^|\/)licenses?$/i.test(relative(folder, entry.parentPath));
  return files.filter(inside).map((entry) => join(entry.parentPath, entry.name)).sort().map((file) => readFileSync(file, "utf8"));
}

/** The same text only has to be in there once, with everything that it's for. */
class Book {
  chapters = new Map();

  add(text, work) {
    const key = text.replace(/\s+/g, " ").trim();
    if (!key) throw new Error(`The license of ${work} is empty.`);
    const chapter = this.chapters.get(key) ?? { text: text.replace(/\r\n?/g, "\n").trim(), works: new Set() };
    chapter.works.add(work);
    this.chapters.set(key, chapter);
  }

  /** For something that has this license, but comes without a text. */
  join(start, work) {
    const chapter = [...this.chapters.values()].find(({ text }) => start.test(text));
    if (!chapter) throw new Error(`There's no text yet for the license of ${work}.`);
    chapter.works.add(work);
  }

  toString() {
    const line = "=".repeat(100);
    const chapters = [...this.chapters.values()].map(({ text, works }) => `${line}\n${[...works].join("\n")}\n${line}\n\n${text}\n`);
    const intro = "Pipe Gremlin contains these works by others. Every license is below the works that it's for.\nNot all of them are in the program for every kind of computer.";
    return [intro, ...chapters].join("\n\n");
  }
}

async function get(address) {
  for (let attempt = 1; ; attempt++) {
    const answer = await fetch(address).catch((error) => ({ ok: false, status: error.message }));
    if (answer.ok) return answer.text();
    if (attempt === 3) throw new Error(`${address} can't be read: ${answer.status}`);
    await new Promise((later) => setTimeout(later, attempt * 2000));
  }
}

async function addDuckDb(book, crate) {
  const digits = crate.version.match(/^1\.(\d+)(\d\d)(\d\d)\./);
  if (!digits) throw new Error(`Which DuckDB is in libduckdb-sys ${crate.version}?`);
  const version = digits.slice(1).map(Number).join(".");
  const source = join(dirname(crate.manifest_path), "duckdb.tar.gz");
  const inside = run("tar", ["-tzf", source]).split("\n").map((path) => path.match(/^duckdb\/third_party\/([^/]+)\//)?.[1]);
  const parts = [...new Set(inside.filter(Boolean))].sort();
  if (!parts.length) throw new Error("There's nothing by others in DuckDB any more? Look at its crate.");
  const others = { thrift: ["thrift/LICENSE"], tdigest: ["LICENSE", "NOTICES"] };
  const files = [["DuckDB", "LICENSE"]];
  for (const part of parts) files.push(...(others[part] ?? ["LICENSE"]).map((file) => [`${part}, in DuckDB`, `third_party/${part}/${file}`]));
  for (const part of ["alp", "alprd"]) files.push([`${part}, in DuckDB`, `src/include/duckdb/storage/compression/${part}/algorithm/LICENSE`]);
  const found = await Promise.all(files.map(([, file]) => get(`https://raw.githubusercontent.com/duckdb/duckdb/v${version}/${file}`)));
  files.forEach(([work], i) => book.add(found[i], work.replace(/DuckDB$/, `DuckDB ${version}`)));
  book.join(/^UNICODE LICENSE V3/i, `Time zones and collations from Unicode, in DuckDB ${version}`);
}

const folder = argv[2];
if (!folder) throw new Error("Where should they go?");
const book = new Book();
const all = crates();
const bare = [];
for (const crate of all) {
  const strange = (crate.license ?? "none").split(/[\s()/]+/).filter((word) => word && !["AND", "OR", "WITH", ...FINE].includes(word));
  if (strange.length) throw new Error(`Nobody looked at this license of ${crate.name} yet: ${strange.join(", ")}`);
  const own = texts(dirname(crate.manifest_path));
  own.forEach((text) => book.add(text, `${crate.name} ${crate.version}`));
  if (!own.length) bare.push(crate);
}
for (const crate of bare) {
  const work = `${crate.name} ${crate.version}`;
  // Crates from the same place have the same license.
  const sister = all.find((other) => crate.repository && other.repository === crate.repository && !bare.includes(other));
  if (sister) texts(dirname(sister.manifest_path)).forEach((text) => book.add(text, work));
  else if (/Apache-2\.0(?! AND)/.test(crate.license) && !/AND/.test(crate.license)) book.join(/^Apache License\s+Version 2\.0, January 2004/, work);
  else throw new Error(`${work} comes without the text of its license, ${crate.license}.`);
}
await addDuckDb(book, all.find((crate) => crate.name === "libduckdb-sys"));
// The world has its own list, which it also shows itself.
const world = readFileSync(join(ROOT, "world/public/licenses.txt"), "utf8").split(/^==== (.+) ====$/m).slice(1);
for (let i = 0; i < world.length; i += 2) book.add(world[i + 1], world[i]);

mkdirSync(folder, { recursive: true });
writeFileSync(join(folder, "third-party.txt"), book.toString());
// Everything that's written in Rust has a part of its standard library in it.
copyFileSync(join(run("rustc", ["--print", "sysroot"]).trim(), "share/doc/rust/COPYRIGHT-library.html"), join(folder, "rust-standard-library.html"));
console.log(`${all.length} crates, ${book.chapters.size} different texts. ${bare.length} crates came without one: ${bare.map((crate) => crate.name).join(", ")}`);
