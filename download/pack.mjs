// Packs programs into what a release consists of: a download for every kind of computer, their checksums and the installer.
//
//     node download/pack.mjs <folder for all of it> <folder with the licenses> linux-x64=<program> mac-arm64=<program> ...
//
// For the kind of computer that this runs on, you can also say here=<program>.

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, cpSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { arch, argv, platform } from "node:process";
import { fileURLToPath } from "node:url";
import { gzipSync } from "node:zlib";

const ROOT = fileURLToPath(new URL("..", import.meta.url));

/** The installer picks one of these. */
export const KINDS = ["linux-x64", "linux-arm64", "mac-arm64", "mac-x64"];

/** When the code was changed last. Without git, that's anyone's guess. */
function moment() {
  try {
    return execFileSync("git", ["-C", ROOT, "log", "-1", "--format=%ct"], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim();
  } catch {
    return "0";
  }
}

export function pack(out, licenses, programs) {
  const strange = Object.keys(programs).find((kind) => !KINDS.includes(kind));
  if (strange) throw new Error(`The installer doesn't know ${strange}. It knows ${KINDS.join(", ")}.`);
  mkdirSync(out, { recursive: true });
  // Everything in there gets published.
  if (readdirSync(out).length) throw new Error(`There's something in ${out} already.`);
  // The same program gives the same download every time. Only the tar of a Mac can't do all of that.
  const gnu = execFileSync("tar", ["--version"], { encoding: "utf8" }).includes("GNU tar");
  const same = gnu ? ["--sort=name", `--mtime=@${moment()}`, "--owner=0", "--group=0", "--numeric-owner"] : [];
  const sums = [];
  const add = (name, bytes) => {
    writeFileSync(join(out, name), bytes);
    sums.push(`${createHash("sha256").update(bytes).digest("hex")}  ${name}\n`);
  };
  for (const [kind, program] of Object.entries(programs)) {
    const table = mkdtempSync(join(tmpdir(), "gremlin-"));
    try {
      const box = join(table, "gremlin");
      cpSync(licenses, join(box, "licenses"), { recursive: true });
      cpSync(join(ROOT, "LICENSE"), join(box, "LICENSE"));
      cpSync(program, join(box, "gremlin"));
      chmodSync(join(box, "gremlin"), 0o755);
      const tar = execFileSync("tar", [...same, "-C", table, "-cf", "-", "gremlin"], { maxBuffer: 2 ** 30 });
      add(`gremlin-${kind}.tar.gz`, gzipSync(tar, { level: 9 }));
    } finally {
      rmSync(table, { recursive: true, force: true });
    }
  }
  add("install.sh", readFileSync(join(ROOT, "download/install.sh")));
  writeFileSync(join(out, "SHA256SUMS"), sums.join(""));
}

if (argv[1] === fileURLToPath(import.meta.url)) {
  const [out, licenses, ...programs] = argv.slice(2);
  if (!programs.length) throw new Error("Which programs? For example: linux-x64=engine/target/release/gremlin");
  const here = `${platform === "darwin" ? "mac" : platform}-${arch}`;
  pack(out, licenses, Object.fromEntries(programs.map((program) => program.replace(/^here=/, `${here}=`).split(/=(.*)/s, 2))));
  console.log(readFileSync(join(out, "SHA256SUMS"), "utf8").trimEnd());
}
