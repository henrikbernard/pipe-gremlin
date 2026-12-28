// Prints what CHANGELOG.md says about a version, for the page of the release. It stops when that version isn't the one in
// this code.
//
//     node download/notes.mjs v0.1.0

import { readFileSync } from "node:fs";
import { argv } from "node:process";
import { fileURLToPath } from "node:url";

export function notes(tag, cargo, changes) {
  const version = cargo.match(/^version = "(.+)"$/m)[1];
  if (tag !== `v${version}`) throw new Error(`This is ${tag}, but engine/Cargo.toml says ${version}.`);
  const text = changes.split(/^## /m).find((part) => part.split("\n", 1)[0].trim() === version);
  const said = text?.split("\n").slice(1).join("\n").trim();
  if (!said) throw new Error(`CHANGELOG.md says nothing about ${version} yet.`);
  return said;
}

if (argv[1] === fileURLToPath(import.meta.url)) {
  const read = (path) => readFileSync(new URL(path, new URL("..", import.meta.url)), "utf8");
  console.log(notes(argv[2], read("engine/Cargo.toml"), read("CHANGELOG.md")));
}
