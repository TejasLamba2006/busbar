// Packs the packages built from a stub binary, installs the tarballs offline and drives the launcher.
//   node --test npm/
import assert from "node:assert/strict";
import { execFile, execFileSync, spawn, spawnSync } from "node:child_process";
import { accessSync, constants, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { after, before, describe, test } from "node:test";
import { promisify } from "node:util";

const run = promisify(execFile);
const root = resolve(import.meta.dirname, "..");
const key = `${process.platform}-${process.arch}`;
const KEYS = ["linux-x64", "linux-arm64", "darwin-x64", "darwin-arm64", "win32-x64"];
// The stub standing in for the binary is a Node script, which Windows cannot run as an .exe.
const RUNNABLE = KEYS.filter((k) => !k.startsWith("win32"));
const VERSION = JSON.parse(readFileSync(join(root, "npm/launcher/package.json"), "utf8")).version;

mkdirSync(join(root, ".tmp"), { recursive: true });
const work = mkdtempSync(join(root, ".tmp/npm-test-"));

// Stands in for busbar: echoes its arguments, exits with a chosen code, or waits for a signal.
const STUB = `#!/usr/bin/env node
const { writeFileSync } = require("node:fs");
const [mode, ...rest] = process.argv.slice(2);
if (mode === "args") process.stdout.write(JSON.stringify(rest));
else if (mode === "exit") process.exit(Number(rest[0]));
else if (process.argv.includes("flags")) process.stdout.write(JSON.stringify({ argv: process.argv.slice(2) }));
else if (mode === "wait") {
  if (rest[1] === "handle") process.on("SIGTERM", () => { writeFileSync(rest[0] + ".term", ""); process.exit(3); });
  writeFileSync(rest[0], String(process.pid));
  setInterval(() => {}, 1000);
}
`;

after(() => rmSync(work, { recursive: true, force: true }));

const npm = (args, cwd) =>
  execFileSync("npm", [...args, "--cache", join(work, "cache"), "--no-audit", "--no-fund", "--ignore-scripts"], { cwd, encoding: "utf8" });

const until = async (condition) => {
  for (let i = 0; i < 250; i++) {
    if (condition()) return;
    await new Promise((done) => setTimeout(done, 20));
  }
  assert.fail("timed out");
};

const alive = (pid) => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};

const launch = (bin, args) => spawn(bin, args, { stdio: ["ignore", "pipe", "pipe"] });
const exited = (child) => new Promise((done) => child.on("close", (code, signal) => done({ code, signal })));

describe("npm workflow", { skip: process.platform === "win32" && "the publish step runs in bash" }, () => {
  // Runs the workflow's own publish script with an `npm` that only notes what it was asked.
  const publish = (version) => {
    const dir = mkdtempSync(join(work, "publish-"));
    for (const name of ["tarballs", "bin", "package"]) mkdirSync(join(dir, name));
    for (const name of ["busbar-ai-native-linux-x64", "busbar-ai"]) {
      writeFileSync(join(dir, "package/package.json"), JSON.stringify({ name, version }));
      execFileSync("tar", ["-czf", `tarballs/${name}-${version}.tgz`, "package"], { cwd: dir });
    }
    writeFileSync(join(dir, "bin/npm"), '#!/bin/sh\n[ "$1" = publish ] || exit 1\necho "$@" >> npm.log\n', { mode: 0o755 });
    const workflow = readFileSync(join(root, ".github/workflows/npm.yml"), "utf8");
    const script = /- name: Publish\n[\s\S]*?run: \|\n((?: {10}.*\n|\n)*)/.exec(workflow)[1].replace(/^ {10}/gm, "");
    execFileSync("bash", ["-e", "-c", script], { cwd: dir, env: { ...process.env, PATH: `${join(dir, "bin")}:${process.env.PATH}` } });
    return readFileSync(join(dir, "npm.log"), "utf8").trim().split("\n").map((line) => [/busbar-ai\S*?(?=-\d)/.exec(line)[0], /--tag (\S+)/.exec(line)[1]]);
  };

  for (const [version, tag] of [["2.0.0", "latest"], ["2.1.0-beta.1", "beta"], ["2.0.1+build-5", "latest"]]) {
    test(`${version} is published under ${tag}, the launcher last`, () => {
      assert.deepEqual(publish(version), [["busbar-ai-native-linux-x64", tag], ["busbar-ai", tag]]);
    });
  }
});

describe("busbar-ai launcher", { skip: !RUNNABLE.includes(key) && `the stub binary cannot run on ${key}` }, () => {
  let full;
  let omitted;

  before(() => {
    const stub = join(work, "stub");
    mkdirSync(stub);
    for (const name of ["busbar", "busbar-app", "busbar.exe", "busbar-app.exe"]) writeFileSync(join(stub, name), STUB);
    const out = join(work, "pkgs");
    mkdirSync(join(work, "tgz"));
    execFileSync("node", [join(root, "npm/build.mjs"), out, ...KEYS.map((k) => `${k}=${stub}`)]);
    for (const name of readdirSync(out)) npm(["pack", "--pack-destination", join(work, "tgz")], join(out, name));
    const tarballs = readdirSync(join(work, "tgz")).map((name) => join(work, "tgz", name));
    const launcher = tarballs.find((t) => /busbar-ai-\d/.test(t));
    full = join(work, "full");
    omitted = join(work, "omitted");
    // Overrides point the launcher's pinned optionalDependencies at the local tarballs.
    const overrides = Object.fromEntries(
      tarballs.filter((t) => t !== launcher).map((t) => [/(busbar-ai-native-[a-z0-9-]+?)-\d/.exec(t)[1], `file:${t}`]),
    );
    for (const dir of [full, omitted]) {
      mkdirSync(dir);
      writeFileSync(join(dir, "package.json"), JSON.stringify({ private: true, dependencies: { "busbar-ai": `file:${launcher}` }, overrides }));
    }
    npm(["install", "--offline"], full);
    npm(["install", "--offline", "--omit=optional"], omitted);
  });

  const busbar = (dir) => join(dir, "node_modules/.bin/busbar");

  test("installs only the matching platform package", () => {
    const installed = readdirSync(join(full, "node_modules")).filter((n) => n.startsWith("busbar-ai-native-"));
    assert.deepEqual(installed, [`busbar-ai-native-${key}`]);
  });

  test("the desktop window is installed next to the gateway", () => {
    const native = join(full, "node_modules", `busbar-ai-native-${key}`, "native");
    for (const name of ["busbar", "busbar-app"]) accessSync(join(native, name), constants.X_OK);
  });

  test("the Windows package holds the two .exe files", () => {
    const native = join(work, "pkgs/busbar-ai-native-win32-x64/native");
    assert.deepEqual(readdirSync(native).sort(), ["busbar-app.exe", "busbar.exe"]);
  });

  test("packages carry the license, no install scripts and one pinned version", () => {
    for (const name of ["busbar-ai", `busbar-ai-native-${key}`]) {
      const dir = join(full, "node_modules", name);
      const manifest = JSON.parse(readFileSync(join(dir, "package.json"), "utf8"));
      assert.equal(manifest.version, VERSION);
      assert.equal(manifest.scripts, undefined);
      const license = readFileSync(join(dir, "LICENSE"), "utf8");
      assert.match(license, /decolua/);
      assert.match(license, /Luqmanul Hakim/);
      for (const [dep, version] of Object.entries(manifest.optionalDependencies ?? {})) {
        assert.match(dep, /^busbar-ai-native-/);
        assert.equal(version, VERSION);
      }
    }
  });

  test("passes arguments through", async () => {
    const { stdout } = await run(busbar(full), ["args", "--a", "b c", "-n", "5", "--", "-x"]);
    assert.deepEqual(JSON.parse(stdout), ["--a", "b c", "-n", "5", "--", "-x"]);
  });

  test("returns the exit code", async () => {
    await assert.rejects(run(busbar(full), ["exit", "7"]), { code: 7 });
  });

  test("a retired flag prints its replacement and exits 2", async () => {
    await assert.rejects(run(busbar(full), ["--update", "args"]), (error) => {
      assert.equal(error.code, 2);
      assert.match(error.stderr, /npm install -g busbar-ai/);
      return true;
    });
  });

  test("the update hint names the npm tag this version is published under", () => {
    const dir = join(work, "hint");
    mkdirSync(dir);
    writeFileSync(join(dir, "cli.js"), readFileSync(join(root, "npm/launcher/cli.js")));
    for (const [version, tag] of [["2.0.0", "latest"], ["2.1.0-beta.1", "beta"]]) {
      writeFileSync(join(dir, "package.json"), JSON.stringify({ version }));
      const { stderr } = spawnSync("node", [join(dir, "cli.js"), "update"], { encoding: "utf8" });
      assert.match(stderr, new RegExp(`busbar-ai@${tag},`));
    }
  });

  test("the old CLI's flags reach the binary", async () => {
    const args = ["-p", "3000", "--save-port", "--host", "127.0.0.1", "-n", "-l", "-t", "flags"];
    const { stdout } = await run(busbar(full), args);
    assert.deepEqual(JSON.parse(stdout), { argv: args });
  });

  test("a retired no-op flag is dropped with a note", async () => {
    const { stdout, stderr } = await run(busbar(full), ["--skip-update", "args", "x"]);
    assert.deepEqual(JSON.parse(stdout), ["x"]);
    assert.match(stderr, /--skip-update was ignored/);
  });

  test("a server started by the updater of busbar-ai 1.x goes to the background", async () => {
    const cli = join(full, "node_modules/busbar-ai/cli.js");
    const args = ["--no-browser", "--skip-update", "--port", "3000", "flags"];
    const { stdout } = await run("node", ["--dns-result-order=ipv4first", cli, ...args]);
    assert.deepEqual(JSON.parse(stdout).argv, ["--no-browser", "--port", "3000", "flags", "--tray"]);
    const { stdout: byHand } = await run("node", [cli, ...args]);
    assert.deepEqual(JSON.parse(byHand).argv, ["--no-browser", "--port", "3000", "flags"]);
  });

  test("SIGTERM reaches the child, which exits with its own code", async () => {
    const pidFile = join(work, "handled.pid");
    const child = launch(busbar(full), ["wait", pidFile, "handle"]);
    const done = exited(child);
    await until(() => existsSync(pidFile));
    const pid = Number(readFileSync(pidFile, "utf8"));
    child.kill("SIGTERM");
    assert.deepEqual(await done, { code: 3, signal: null });
    assert.ok(existsSync(`${pidFile}.term`));
    assert.equal(alive(pid), false);
  });

  test("a child killed by SIGTERM takes the launcher down with the same signal", async () => {
    const pidFile = join(work, "default.pid");
    const child = launch(busbar(full), ["wait", pidFile]);
    const done = exited(child);
    await until(() => existsSync(pidFile));
    const pid = Number(readFileSync(pidFile, "utf8"));
    child.kill("SIGTERM");
    assert.deepEqual(await done, { code: null, signal: "SIGTERM" });
    assert.equal(alive(pid), false);
  });

  test("a missing platform package prints one clear line", async () => {
    await assert.rejects(run(busbar(omitted), ["args"]), (error) => {
      assert.equal(error.code, 1);
      assert.match(error.stderr, new RegExp(`^busbar-ai: the platform package busbar-ai-native-${key} is not installed`));
      assert.equal(error.stderr.trim().split("\n").length, 1);
      return true;
    });
  });

  test("an unsupported platform prints one clear line", async () => {
    const preload = join(work, "sunos.cjs");
    writeFileSync(preload, 'Object.defineProperty(process, "platform", { value: "sunos" });');
    const cli = join(full, "node_modules/busbar-ai/cli.js");
    await assert.rejects(run("node", ["-r", preload, cli, "args"]), (error) => {
      assert.equal(error.code, 1);
      assert.match(error.stderr, /^busbar-ai: unsupported platform sunos-/);
      assert.equal(error.stderr.trim().split("\n").length, 1);
      return true;
    });
  });
});
