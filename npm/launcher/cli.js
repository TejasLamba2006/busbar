#!/usr/bin/env node
"use strict";
// Runs the platform package's native binary with the same arguments, signals, stdio and exit status.
const { spawn } = require("node:child_process");
const { constants } = require("node:os");
const { dirname, join } = require("node:path");

const pkg = require("./package.json");

function fail(message, code = 1) {
  console.error(`busbar-ai: ${message}`);
  process.exit(code);
}

// What the Node CLI of busbar-ai 1.x accepted before the command word and the Rust binary does not.
// "stop" prints the replacement and exits; "drop" notes it and runs on without the flag.
// A beta follows the npm tag beta; for a stable version that tag may name an older beta.
const TAG = pkg.version.split("+")[0].includes("-") ? "beta" : "latest";
const UPDATE = ["stop", `update is done with npm: npm install -g busbar-ai@${TAG}, then 'busbar restart'`];
const SKIP_UPDATE = ["drop", "--skip-update was ignored: automatic updates stay off until you turn them on"];
const RETIRED_FLAGS = Object.setPrototypeOf({
  "--update": UPDATE, "--skip-update": SKIP_UPDATE,
  "-v": ["stop", "-v is gone: use --version"],
}, null);
// Flags the binary takes whose value may be the next argument.
const VALUE_FLAGS = new Set(["-p", "--port", "-H", "--host"]);
const RETIRED_COMMANDS = Object.setPrototypeOf({
  update: UPDATE,
  show: ["stop", "'busbar show' is gone and has no replacement; 'busbar connect <server-url> --dry-run' prints what connect would write"],
  xai: ["stop", "'busbar xai video' is gone: send the request to the gateway's POST /v1/videos/generations"],
}, null);

// Rust root flags need '=' for a value, so every token before the command word is a flag.
function applyRetired(args) {
  const kept = [];
  let i = 0;
  for (; i < args.length && args[i].startsWith("-"); i++) {
    const retired = RETIRED_FLAGS[args[i].split("=")[0]];
    if (!retired) {
      kept.push(args[i]);
      if (VALUE_FLAGS.has(args[i]) && i + 1 < args.length) kept.push(args[++i]);
    } else if (retired[0] === "stop") {
      fail(retired[1], 2);
    } else {
      console.error(`busbar-ai: ${retired[1]}`);
    }
  }
  const retired = RETIRED_COMMANDS[args[i]];
  if (retired && (args[i] !== "xai" || args[i + 1] === "video")) fail(retired[1], 2);
  return kept.concat(args.slice(i));
}

const argv = process.argv.slice(2);
// How the updater of busbar-ai 1.x starts the version it installed: detached, with no terminal. As a
// foreground server nothing could stop it, so it goes to the background, where 'busbar stop' finds it.
const updated = process.execArgv.includes("--dns-result-order=ipv4first") && argv.slice(0, 2).join() === "--no-browser,--skip-update";
const args = applyRetired(updated ? [...argv, "--tray"] : argv);

const key = `${process.platform}-${process.arch}`;
const name = `busbar-ai-native-${key}`;
const supported = Object.keys(pkg.optionalDependencies || {}).map((n) => n.slice("busbar-ai-native-".length));
if (!supported.includes(key)) {
  fail(`unsupported platform ${key} (supported: ${supported.join(", ")})`);
}

let binary;
try {
  const file = process.platform === "win32" ? "busbar.exe" : "busbar";
  binary = join(dirname(require.resolve(`${name}/package.json`)), "native", file);
} catch {
  fail(`the platform package ${name} is not installed (installed with --omit=optional?); reinstall with: npm install -g busbar-ai@${pkg.version}`);
}

const child = spawn(binary, args, { stdio: "inherit" });
child.on("error", (error) => fail(`cannot run ${binary}: ${error.message}`));

// On a terminal SIGINT, SIGHUP and SIGQUIT already reach the child through the process group, and a
// second signal makes the gateway quit without draining.
const forwarded = process.stdin.isTTY ? ["SIGTERM"] : ["SIGTERM", "SIGINT", "SIGHUP", "SIGQUIT"];
// Windows has no signals to forward: `kill` ends the child at once, and Ctrl+C already reaches
// every process on the console. The launcher only has to stay until the child has drained.
const relay = process.platform === "win32" ? () => {} : (signal) => child.kill(signal);
for (const signal of forwarded) process.on(signal, () => relay(signal));

child.on("exit", (code, signal) => {
  if (signal === null) process.exit(code);
  for (const s of forwarded) process.removeAllListeners(s);
  process.kill(process.pid, signal);
  // Node ignores some signals (SIGPIPE), so the kill above may do nothing.
  process.exit(128 + constants.signals[signal]);
});
