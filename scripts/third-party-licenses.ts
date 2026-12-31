// Writes THIRD-PARTY-LICENSES.txt, the notices a release bundles for the Rust crates and npm
// packages compiled into the app, and fails on a license that src-tauri/about.toml doesn't accept.
//
//   cargo install --locked cargo-about --version 0.9.3 --features cli
//   bun scripts/third-party-licenses.ts
import { execFileSync } from "node:child_process";
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { build, type Rolldown } from "vite";
// @ts-expect-error Bun imports TOML; TypeScript doesn't know it.
import about from "../src-tauri/about.toml";

process.chdir(join(import.meta.dirname, ".."));
const accepted = new Set<string>(about.accepted);
// What the owner should know about: licenses accepted only by exception, and missing texts.
const flagged = new Set<string>();
// Keyed by the text without its whitespace, so that each notice appears once.
const notices = new Map<string, { text: string; users: Set<string> }>();

function add(text: string, user: string) {
  const key = text.replace(/\s+/g, " ").trim();
  const notice = notices.get(key) ?? { text: text.trim(), users: new Set<string>() };
  notices.set(key, notice);
  notice.users.add(user);
}

type Crate = { id: string; name: string; version: string; manifest_path: string };
const rust: {
  crates: { package: Crate; license: string }[];
  licenses: { id: string; text: string; source_path: string | null; used_by: { crate: Crate }[] }[];
} = JSON.parse(
  execFileSync(
    process.env.CARGO ?? "cargo",
    [
      ...["about", "generate", "--locked", "--fail", "--format", "json"],
      ...["--config", "src-tauri/about.toml", "--manifest-path", "src-tauri/Cargo.toml"],
    ],
    { encoding: "utf8", maxBuffer: 1 << 28, stdio: ["ignore", "pipe", "inherit"] },
  ),
);

const licenseFile = /^(licen[cs]e|copying|copyright|notice|unlicense)(?!.*\.(rs|spdx)$)/i;
const labels = new Map<string, string>();
const withoutFile = new Set<string>();
for (const { package: crate, license } of rust.crates) {
  if (crate.name === "t3bruny") continue;
  const url = `https://crates.io/crates/${crate.name}/${crate.version}`;
  const label = `crate ${crate.name} ${crate.version} (${license}) ${url}`;
  labels.set(crate.id, label);

  // Every license and notice file the crate ships, vendored code's included. cargo-about's texts
  // leave some of these out.
  const root = dirname(crate.manifest_path);
  const files = readdirSync(root, { recursive: true, withFileTypes: true }).filter(
    (f) => f.isFile() && licenseFile.test(f.name),
  );
  for (const file of files) add(readFileSync(join(file.parentPath, file.name), "utf8"), label);
  if (files.length === 0) {
    withoutFile.add(crate.id);
    flagged.add(`no license file: ${label}`);
  }
}
for (const { id, text, used_by } of rust.licenses) {
  for (const { crate } of used_by) {
    const label = labels.get(crate.id);
    if (!label) continue;
    if (!accepted.has(id)) flagged.add(`${id}: ${label}`);
    // For a crate without a file of its own, cargo-about supplies the license's standard text.
    if (withoutFile.has(crate.id)) add(text, `${label}, ships no license file`);
  }
}

// Vite lists the packages that end up in the frontend bundle.
const { output } = (await build({
  logLevel: "warn",
  build: { write: false, license: { fileName: "licenses.json" } },
})) as Rolldown.RolldownOutput;
const report = output.find((file) => file.fileName === "licenses.json");
if (report?.type !== "asset") throw new Error("Vite reported no licenses");
const packages: { name: string; version: string; identifier?: string; text?: string }[] =
  JSON.parse(String(report.source));
const rejected: string[] = [];
for (const { name, version, identifier = "unknown", text } of packages) {
  const url = `https://www.npmjs.com/package/${name}/v/${version}`;
  const label = `npm ${name} ${version} (${identifier}) ${url}`;
  // Stricter than cargo-about: every license an expression names must be accepted.
  const licenses = identifier.replace(/[()]/g, "").split(/ (?:OR|AND) /);
  if (!licenses.every((license) => accepted.has(license))) rejected.push(label);
  // Some packages ship nothing, or only an SPDX manifest, instead of the license itself.
  if (text && !text.startsWith("SPDXVersion:")) {
    add(text, label);
    continue;
  }
  // Opener 2.7.3 ships only LICENSE.spdx on npm. Its Rust crate comes from the same
  // upstream commit (8c588be430d803019702f401e80b7cd5f1949aea) and ships both texts.
  if (name === "@tauri-apps/plugin-opener" && version === "2.7.3") {
    const opener = rust.crates.find(
      ({ package: crate }) => crate.name === "tauri-plugin-opener" && crate.version === version,
    );
    if (!opener) throw new Error(`Missing matching Rust crate for ${label}`);
    const root = dirname(opener.package.manifest_path);
    for (const file of ["LICENSE_MIT", "LICENSE_APACHE-2.0"]) {
      add(readFileSync(join(root, file), "utf8"), label);
    }
    continue;
  }
  flagged.add(`no license text: ${label}`);
  add(text ?? "No license file.", label);
}
if (rejected.length > 0) {
  throw new Error(`src-tauri/about.toml doesn't accept the license of:\n${rejected.join("\n")}`);
}

const sections = [...notices.values()].map(
  ({ text, users }) => `${"=".repeat(80)}\n${[...users].sort().join("\n")}\n\n${text}\n`,
);
writeFileSync(
  "THIRD-PARTY-LICENSES.txt",
  `Third-party software compiled into t3bruny, with its license notices.
t3bruny's own terms are in LICENSE and NOTICE.

${sections.join("\n")}`,
);
console.log(`THIRD-PARTY-LICENSES.txt: ${labels.size} crates, ${packages.length} npm packages`);
console.log(`For the owner to check:\n${[...flagged].sort().join("\n")}`);
