// Installs small programs that only look like Gremlin, on all kinds of computers that aren't really there.

import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { chmodSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import { after, before, beforeEach, test } from "node:test";
import { fileURLToPath } from "node:url";

import { KINDS, pack } from "./pack.mjs";

const INSTALLER = fileURLToPath(new URL("install.sh", import.meta.url));
// What it uses, besides the ones that tell what kind of computer this is.
const TOOLS = "cat chmod cp cut dirname grep gzip head mkdir mktemp mv openssl rm sed sh shasum sha256sum tar tr curl wget".split(" ");

const place = mkdtempSync(join(tmpdir(), "gremlin-install-"));
const release = join(place, "release");
let server;
let address;
/** What the server was asked for. */
let asked = [];
let home;
let bin;

const program = (version, kind) => `#!/bin/sh\n# Walk around inside your data pipeline.\necho "gremlin ${version}"\nexit 0\n${kind}\n`;

function script(path, text) {
  writeFileSync(path, `#!/bin/sh\n${text}\n`);
  chmodSync(path, 0o755);
}

function publish(version, make = program) {
  mkdirSync(join(place, "licenses"), { recursive: true });
  writeFileSync(join(place, "licenses/third-party.txt"), "Everyone else");
  const programs = KINDS.map((kind) => {
    const path = join(place, kind);
    writeFileSync(path, make(version, kind));
    return [kind, path];
  });
  rmSync(release, { recursive: true, force: true });
  pack(release, join(place, "licenses"), Object.fromEntries(programs));
}

/** Runs the installer on a computer like this one. */
async function install({ system = "Linux", processor = "x86_64", libc = "glibc 2.39", bits = "64", without = [], env = {}, arm = "", folder, text } = {}) {
  rmSync(bin, { recursive: true, force: true });
  mkdirSync(bin);
  for (const tool of TOOLS.filter((tool) => !without.includes(tool))) {
    const real = process.env.PATH.split(delimiter).map((folder) => join(folder, tool)).find(existsSync);
    if (real) symlinkSync(real, join(bin, tool));
  }
  script(join(bin, "uname"), `case $1 in -s) echo '${system}' ;; -m) echo '${processor}' ;; esac`);
  script(join(bin, "getconf"), `case $1 in LONG_BIT) echo ${bits} ;; *) ${libc ? `echo '${libc}'` : "exit 1"} ;; esac`);
  script(join(bin, "ldd"), "echo 'musl libc (x86_64)' >&2; exit 1");
  script(join(bin, "sysctl"), arm ? `echo ${arm}` : "exit 1");
  // The way people start it: the shell reads it from a pipe.
  const child = spawn(join(bin, "sh"), [], {
    cwd: folder,
    env: { HOME: home, PATH: bin, SHELL: "/bin/bash", GREMLIN_FROM: address, ...env },
    stdio: ["pipe", "pipe", "pipe"],
  });
  child.stdin.end(text ?? readFileSync(INSTALLER));
  let said = "";
  for (const stream of [child.stdout, child.stderr]) stream.on("data", (part) => (said += part));
  const code = await new Promise((done) => child.on("close", done));
  return { code, said };
}

const installed = (folder = join(home, ".local/bin")) => readFileSync(join(folder, "gremlin"), "utf8");

function everything(folder) {
  return existsSync(folder) ? readdirSync(folder, { recursive: true }).sort() : [];
}

before(async () => {
  server = createServer((request, response) => {
    asked.push(request.url);
    const file = join(release, request.url.split("/").pop());
    response.writeHead(existsSync(file) ? 200 : 404).end(existsSync(file) ? readFileSync(file) : "Not Found");
  });
  await new Promise((ready) => server.listen(0, "127.0.0.1", ready));
  address = `http://127.0.0.1:${server.address().port}`;
});

beforeEach(() => {
  asked = [];
  home = mkdtempSync(join(place, "home-"));
  bin = join(place, "bin");
  publish("1.2.3");
});

after(() => {
  server.close();
  rmSync(place, { recursive: true, force: true });
});

test("puts one program in ~/.local/bin and nothing anywhere else", async () => {
  const { code, said } = await install();
  assert.equal(code, 0, said);
  assert.deepEqual(everything(home), [".local", ".local/bin", ".local/bin/gremlin"]);
  assert.equal(statSync(join(home, ".local/bin/gremlin")).mode & 0o777, 0o755);
  assert.match(said, /gremlin 1\.2\.3 is in .*\/\.local\/bin now\./);
  assert.match(said, /gremlin example/);
});

test("takes the one for this computer", async () => {
  const computers = [
    [{ system: "Linux", processor: "x86_64" }, "linux-x64"],
    [{ system: "Linux", processor: "amd64" }, "linux-x64"],
    [{ system: "Linux", processor: "aarch64" }, "linux-arm64"],
    [{ system: "Linux", processor: "x86_64", libc: "glibc 2.28" }, "linux-x64"],
    [{ system: "Darwin", processor: "arm64", arm: "1", libc: "" }, "mac-arm64"],
    [{ system: "Darwin", processor: "x86_64", libc: "" }, "mac-x64"],
    [{ system: "Darwin", processor: "x86_64", arm: "0", libc: "" }, "mac-x64"],
    [{ system: "Darwin", processor: "x86_64", arm: "1", libc: "" }, "mac-arm64"],
  ];
  for (const [computer, kind] of computers) {
    const { code, said } = await install(computer);
    assert.equal(code, 0, said);
    assert.equal(installed(), program("1.2.3", kind), JSON.stringify(computer));
  }
});

test("says so when there's nothing for this computer", async () => {
  const computers = [
    [{ libc: "" }, /musl/],
    [{ libc: "glibc 2.27" }, /glibc 2\.28 or newer.*This Linux has 2\.27/],
    [{ libc: "glibc 2.5" }, /glibc 2\.28 or newer/],
    [{ processor: "armv7l" }, /only a Gremlin for x86-64 and ARM64.*armv7l/],
    [{ processor: "aarch64", bits: "32" }, /64-bit/],
    [{ system: "FreeBSD", processor: "amd64" }, /FreeBSD/],
    [{ system: "MINGW64_NT-10.0-26100" }, /Windows/],
  ];
  for (const [computer, wanted] of computers) {
    const { code, said } = await install(computer);
    assert.equal(code, 1, said);
    assert.match(said, wanted);
  }
  assert.deepEqual([asked, everything(home)], [[], []]);
});

test("replaces an older one", async () => {
  await install();
  publish("1.3.0");
  const { code, said } = await install();
  assert.equal(code, 0, said);
  assert.match(said, /gremlin 1\.3\.0 is in/);
  assert.equal(installed(), program("1.3.0", "linux-x64"));
});

test("keeps the old one when something is wrong with the new one", async () => {
  await install();
  const old = installed();
  const kept = (code, said, wanted) => {
    assert.equal(code, 1, said);
    assert.match(said, wanted);
    assert.match(said, /othing was installed/);
    assert.deepEqual([installed(), everything(join(home, ".local/bin"))], [old, ["gremlin"]]);
  };
  const file = join(release, "gremlin-linux-x64.tar.gz");

  publish("1.3.0");
  writeFileSync(file, readFileSync(file).subarray(0, 100));
  let { code, said } = await install();
  kept(code, said, /checksum.*is wrong/);

  publish("1.3.0");
  writeFileSync(join(release, "SHA256SUMS"), "");
  ({ code, said } = await install());
  kept(code, said, /checksum.*is wrong/);

  publish("1.3.0");
  rmSync(file);
  ({ code, said } = await install());
  kept(code, said, /didn't work/);

  publish("1.3.0", () => "#!/bin/sh\necho 'GLIBC_2.99 not found' >&2\nexit 1\n");
  ({ code, said } = await install());
  kept(code, said, /doesn't run on this computer.*GLIBC_2\.99 not found/);
});

test("doesn't touch another program with the same name", async () => {
  const folder = join(home, ".local/bin");
  mkdirSync(folder, { recursive: true });
  script(join(folder, "gremlin"), "echo 'Breaks servers'");
  const { code, said } = await install();
  assert.equal(code, 1);
  assert.match(said, /something else called gremlin/);
  assert.match(installed(), /Breaks servers/);
  assert.deepEqual(asked, []);

  // It's fine in another folder, but the shell finds the wrong one then.
  const other = join(home, "some where");
  const elsewhere = await install({ env: { GREMLIN_TO: other, PATH: `${bin}:${folder}:${other}` } });
  assert.equal(elsewhere.code, 0, elsewhere.said);
  assert.equal(installed(other), program("1.2.3", "linux-x64"));
  assert.match(elsewhere.said, /another program with this name first: .*\/\.local\/bin\/gremlin/);
  assert.match(elsewhere.said, /'.*\/some where\/gremlin' example/);
});

test("stays away from everything that isn't a normal file", async () => {
  const folder = join(home, ".local/bin");
  const path = join(folder, "gremlin");
  const things = {
    folder: () => mkdirSync(path),
    "link to nowhere": () => symlinkSync("/not/there/any/more", path),
    pipe: () => execFileSync("mkfifo", [path]),
  };
  for (const [what, make] of Object.entries(things)) {
    rmSync(folder, { recursive: true, force: true });
    mkdirSync(folder, { recursive: true });
    make();
    const before = lstatSync(path).ino;
    const { code, said } = await install();
    assert.equal(code, 1, `${what}: ${said}`);
    assert.match(said, /something else called gremlin/);
    assert.deepEqual([lstatSync(path).ino, everything(folder)], [before, ["gremlin"]], what);
  }
  assert.deepEqual(asked, []);
});

test("doesn't replace what came there in the meantime", async () => {
  const folder = join(home, ".local/bin");
  // Starting the new one is the last thing it does before that.
  publish("1.3.0", (version, kind) => `${program(version, kind).replace("exit 0", "")}rm -f '${folder}/gremlin'; echo other > '${folder}/gremlin'\n`);
  const { code, said } = await install();
  assert.equal(code, 1, said);
  assert.match(said, /something else called gremlin/);
  assert.equal(installed(), "other\n");
});

test("gives no advice that does something else in a folder with a strange name", async () => {
  for (const name of ["it's here", 'say "hi"', "$(touch oops)", "a`b", "back\\slash", "one:two"]) {
    const { code, said } = await install({ env: { GREMLIN_TO: join(home, name) } });
    assert.equal(code, 0, said);
    assert.equal(installed(join(home, name)), program("1.2.3", "linux-x64"));
    assert.match(said, /add it to your PATH/);
    assert.doesNotMatch(said, /export PATH/);
  }
});

test("explains how the shell finds it, but only when it doesn't", async () => {
  const folder = join(home, ".local/bin");
  const known = await install({ env: { PATH: `${bin}:${folder}/` } });
  assert.equal(known.code, 0, known.said);
  assert.doesNotMatch(known.said, /doesn't look|whole path/);

  const linux = { "/bin/bash": ".bashrc", "/usr/bin/zsh": ".zshrc", "/bin/dash": ".profile" };
  for (const [shell, settings] of Object.entries(linux)) {
    const { said } = await install({ env: { SHELL: shell } });
    const line = said.split("\n").find((line) => line.includes("export PATH"));
    assert.equal(line, `    echo 'export PATH="${folder}:$PATH"' >> ~/${settings}`);
  }
  const mac = { system: "Darwin", processor: "arm64", arm: "1", libc: "" };
  assert.match((await install({ ...mac, env: { SHELL: "/bin/bash" } })).said, /~\/\.bash_profile/);
  assert.match((await install({ env: { SHELL: "/usr/bin/fish" } })).said, /fish_add_path '.*\/\.local\/bin'/);
  assert.deepEqual(everything(home), [".local", ".local/bin", ".local/bin/gremlin"], "It never changes those files itself");
});

test("works with what there is", async () => {
  const has = (tool) => process.env.PATH.split(delimiter).some((folder) => existsSync(join(folder, tool)));
  // Not everyone has all of them, and then there's nothing to try.
  for (const [tool, without] of [["wget", ["curl"]], ["shasum", ["sha256sum"]], ["openssl", ["sha256sum", "shasum"]]]) {
    if (!has(tool)) continue;
    rmSync(join(home, ".local"), { recursive: true, force: true });
    const { code, said } = await install({ without });
    assert.equal(code, 0, `${tool}: ${said}`);
    assert.equal(installed(), program("1.2.3", "linux-x64"));
  }
  const nothing = await install({ without: ["curl", "wget"] });
  assert.deepEqual([nothing.code, /needs curl or GNU Wget/.test(nothing.said)], [1, true]);
  // The wget of BusyBox doesn't check certificates.
  const box = join(place, "busybox");
  mkdirSync(box, { recursive: true });
  script(join(box, "wget"), "echo 'BusyBox v1.37.0 multi-call binary.' >&2; exit 1");
  const busybox = await install({ without: ["curl", "wget"], env: { PATH: `${bin}:${box}` } });
  assert.deepEqual([busybox.code, /needs curl or GNU Wget/.test(busybox.said)], [1, true]);
  const folder = await install({ without: ["curl", "wget"], env: { GREMLIN_FROM: release } });
  assert.equal(folder.code, 0, folder.said);
});

test("also works from a folder with a setting that confuses cd", async () => {
  mkdirSync(join(home, "far/away"), { recursive: true });
  mkdirSync(join(home, "here"));
  const { code, said } = await install({ folder: join(home, "here"), env: { CDPATH: join(home, "far"), GREMLIN_TO: "away" } });
  assert.equal(code, 0, said);
  assert.equal(installed(join(home, "here/away")), program("1.2.3", "linux-x64"));
  assert.deepEqual(everything(join(home, "far")), ["away"]);
});

test("does nothing when only half of it arrived", async () => {
  const whole = readFileSync(INSTALLER, "utf8");
  for (const part of [0.25, 0.5, 0.75, 0.99]) {
    await install({ text: whole.slice(0, whole.length * part) });
  }
  assert.deepEqual([asked, everything(home)], [[], []]);
});

test("gets it from GitHub, and can get an older version", async () => {
  // Nothing leaves this computer: this curl only says what it was asked.
  const curl = join(place, "asks");
  mkdirSync(curl, { recursive: true });
  script(join(curl, "curl"), `echo "$@" >> "$HOME/asked"; exit 22`);
  const asks = async (env) => {
    const { code } = await install({ env: { GREMLIN_FROM: "", ...env, PATH: `${curl}:${bin}` } });
    assert.equal(code, 1);
    const line = readFileSync(join(home, "asked"), "utf8").trim().split("\n").pop();
    assert.match(line, /--proto =https --proto-redir =https/);
    return line.split(" ").pop();
  };
  const releases = "https://github.com/henrikbernard/pipe-gremlin/releases";
  assert.equal(await asks({}), `${releases}/latest/download/SHA256SUMS`);
  assert.equal(await asks({ GREMLIN_VERSION: "0.1.0" }), `${releases}/download/v0.1.0/SHA256SUMS`);
  assert.equal(await asks({ GREMLIN_VERSION: "v0.1.0" }), `${releases}/download/v0.1.0/SHA256SUMS`);
});
