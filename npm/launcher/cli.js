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
const PORT = ["stop", "-p/--port is gone: set PORT=<port> in the environment or in a .env file (the default is now 20130, was 20128)"];
const HOST = ["stop", "-H/--host is gone: set HOST=<host> in the environment or in a .env file (unset binds every interface)"];
const LOG = ["stop", "-l/--log is gone: 'busbar serve' runs in the foreground and prints the log, 'busbar logs' prints the tail of the background log"];
const TRAY = ["stop", "-t/--tray is gone: 'busbar start' runs the gateway in the background, 'busbar service install' starts it at boot"];
const UPDATE = ["stop", "update is done with npm: npm install -g busbar-ai@next, then 'busbar restart'"];
const NO_BROWSER = ["drop", "-n/--no-browser was ignored: the gateway never opens a browser by itself"];
const SKIP_UPDATE = ["drop", "--skip-update was ignored: the gateway only updates itself with --auto-update"];
const RETIRED_FLAGS = Object.setPrototypeOf({
  "-p": PORT, "--port": PORT, "-H": HOST, "--host": HOST,
  "--save-port": ["stop", "--save-port is gone: put PORT=<port> in a .env file in the directory you start it from"],
  "-l": LOG, "--log": LOG, "-t": TRAY, "--tray": TRAY,
  "--update": UPDATE, "-n": NO_BROWSER, "--no-browser": NO_BROWSER, "--skip-update": SKIP_UPDATE,
  "-v": ["stop", "-v is gone: use --version"],
}, null);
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

const args = applyRetired(process.argv.slice(2));

const key = `${process.platform}-${process.arch}`;
const name = `busbar-ai-native-${key}`;
const supported = Object.keys(pkg.optionalDependencies || {}).map((n) => n.slice("busbar-ai-native-".length));
if (!supported.includes(key)) {
  fail(`unsupported platform ${key} (supported: ${supported.join(", ")})`);
}

let binary;
try {
  binary = join(dirname(require.resolve(`${name}/package.json`)), "native", "rs-router");
} catch {
  fail(`the platform package ${name} is not installed (installed with --omit=optional?); reinstall with: npm install -g busbar-ai@${pkg.version}`);
}

const child = spawn(binary, args, { stdio: "inherit" });
child.on("error", (error) => fail(`cannot run ${binary}: ${error.message}`));

// On a terminal SIGINT, SIGHUP and SIGQUIT already reach the child through the process group, and a
// second signal makes the gateway quit without draining.
const forwarded = process.stdin.isTTY ? ["SIGTERM"] : ["SIGTERM", "SIGINT", "SIGHUP", "SIGQUIT"];
for (const signal of forwarded) process.on(signal, () => child.kill(signal));

child.on("exit", (code, signal) => {
  if (signal === null) process.exit(code);
  for (const s of forwarded) process.removeAllListeners(s);
  process.kill(process.pid, signal);
  // Node ignores some signals (SIGPIPE), so the kill above may do nothing.
  process.exit(128 + constants.signals[signal]);
});
