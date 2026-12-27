// Writes the npm packages: busbar-ai (launcher) and one busbar-ai-native-<platform> per binary.
//   node npm/build.mjs <out-dir> linux-x64=<dir> linux-arm64=<dir> darwin-x64=<dir> darwin-arm64=<dir> win32-x64=<dir>
// Each <dir> holds the gateway `rs-router` and its desktop window `busbar-app` (`.exe` for win32).
// Version and metadata come from npm/launcher/package.json. Nothing is published here.
import { chmodSync, copyFileSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");
const PLATFORMS = {
  "linux-x64": { os: "linux", cpu: "x64" },
  "linux-arm64": { os: "linux", cpu: "arm64" },
  "darwin-x64": { os: "darwin", cpu: "x64" },
  "darwin-arm64": { os: "darwin", cpu: "arm64" },
  "win32-x64": { os: "win32", cpu: "x64" },
};

const [outArg, ...pairs] = process.argv.slice(2);
const dirs = Object.fromEntries(pairs.map((pair) => pair.split(/=(.*)/s, 2)));
const missing = Object.keys(PLATFORMS).filter((key) => !dirs[key]);
const unknown = Object.keys(dirs).filter((key) => !PLATFORMS[key]);
if (!outArg || missing.length || unknown.length) {
  console.error(`usage: node npm/build.mjs <out-dir> ${Object.keys(PLATFORMS).map((k) => `${k}=<dir>`).join(" ")}`);
  if (missing.length) console.error(`missing: ${missing.join(", ")}`);
  if (unknown.length) console.error(`unknown: ${unknown.join(", ")}`);
  process.exit(2);
}
const out = resolve(outArg);

const launcher = JSON.parse(readFileSync(join(root, "npm/launcher/package.json"), "utf8"));
const license = join(root, "LICENSE");

function writePackage(dir, manifest) {
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "package.json"), `${JSON.stringify(manifest, null, 2)}\n`);
  copyFileSync(license, join(dir, "LICENSE"));
}

const optionalDependencies = {};
for (const [key, { os, cpu }] of Object.entries(PLATFORMS)) {
  const name = `busbar-ai-native-${key}`;
  const dir = join(out, name);
  optionalDependencies[name] = launcher.version;
  writePackage(dir, {
    name,
    version: launcher.version,
    description: `Busbar gateway binary for ${os} ${cpu}; install busbar-ai instead`,
    license: launcher.license,
    repository: launcher.repository,
    os: [os],
    cpu: [cpu],
    files: ["native", "LICENSE"],
    publishConfig: launcher.publishConfig,
  });
  mkdirSync(join(dir, "native"));
  // Named `busbar` so service units and restarts, which skip the launcher, run as Busbar too.
  // It looks for `busbar-app` next to itself.
  const exe = os === "win32" ? ".exe" : "";
  for (const [from, to] of [["rs-router", "busbar"], ["busbar-app", "busbar-app"]].map((pair) => pair.map((file) => file + exe))) {
    copyFileSync(join(dirs[key], from), join(dir, "native", to));
    chmodSync(join(dir, "native", to), 0o755);
  }
}

const dir = join(out, "busbar-ai");
writePackage(dir, { ...launcher, optionalDependencies });
copyFileSync(join(root, "npm/launcher/cli.js"), join(dir, "cli.js"));
copyFileSync(join(root, "npm/launcher/README.md"), join(dir, "README.md"));
chmodSync(join(dir, "cli.js"), 0o755);
console.log(`wrote ${Object.keys(optionalDependencies).length + 1} packages for ${launcher.version} in ${out}`);
