// Package a self-contained portable Linux bundle for Auto Store via AutoPacs.
// Usage:
//   bun scripts/package-linux.mjs --output-dir <dir> --commit <40-hex> --tag <vX.Y.Z>
//     [--bridge <path>] [--launcher <path>] [--patch-from-dir <oldBundleDir>]
//     [--packager <pacs-packager>] [--products <products.at>]
//     [--approvals <approved-repositories.json>] [--release-notes <text>]
//     [--arch <aarch64|x86_64>]

import { cpSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { packagePayload } from "../../auto-pacs/scripts/package-payload.mjs";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const pacsRoot = resolve(repoRoot, "..", "auto-pacs");
const hostArch = process.arch === "arm64" ? "aarch64" : process.arch === "x64" ? "x86_64" : process.arch;

function defaultBridgePath() {
  const release = join(repoRoot, "bridge", "target", "release", "auto-store-bridge");
  if (existsSync(release)) return release;
  return join(repoRoot, "bridge", "target", "debug", "auto-store-bridge");
}

function copyThemesDir(srcDir, dstDir) {
  if (!existsSync(srcDir)) throw new Error(`missing vendor/themes directory: ${srcDir}`);
  mkdirSync(dstDir, { recursive: true });
  for (const name of readdirSync(srcDir)) {
    const src = join(srcDir, name);
    const stat = lstatSync(src);
    if (stat.isSymbolicLink()) {
      throw new Error(`symlink is not allowed in vendor/themes: ${src}`);
    }
    if (stat.isFile()) {
      cpSync(src, join(dstDir, name));
    }
  }
}

function copyTreeNoSymlinks(srcDir, dstDir, label) {
  if (!existsSync(srcDir)) throw new Error(`missing ${label} directory: ${srcDir}`);
  mkdirSync(dstDir, { recursive: true });
  for (const name of readdirSync(srcDir)) {
    const src = join(srcDir, name);
    const dst = join(dstDir, name);
    const stat = lstatSync(src);
    if (stat.isSymbolicLink()) {
      throw new Error(`symlink is not allowed in ${label}: ${src}`);
    }
    if (stat.isDirectory()) {
      copyTreeNoSymlinks(src, dst, label);
    } else if (stat.isFile()) {
      cpSync(src, dst);
    }
  }
}

export function packageAutoStoreLinux({
  outputDir,
  commit,
  tag,
  version,
  arch = hostArch,
  bridge,
  launcher,
  patchFromDir,
  packager = process.env.PACS_PACKAGER,
  products = join(pacsRoot, "catalog", "products.at"),
  approvals = join(pacsRoot, "catalog", "approved-repositories.json"),
  releaseNotes,
}) {
  if (!outputDir) throw new Error("--output-dir is required");
  if (!commit || !/^[0-9a-f]{40}$/u.test(commit)) throw new Error("--commit must be 40 lowercase hex chars");
  if (!tag) throw new Error("--tag is required");

  const bridgeFull = resolve(bridge ?? defaultBridgePath());
  if (!existsSync(bridgeFull)) throw new Error(`missing auto-store-bridge binary: ${bridgeFull}`);
  const launcherFull = resolve(launcher ?? join(dirname(bridgeFull), "auto-store"));
  if (!existsSync(launcherFull)) throw new Error(`missing auto-store launcher binary: ${launcherFull}`);

  const stage = mkdtempSync(join(tmpdir(), "auto-store-pkg-"));
  try {
    const inputDir = join(stage, "input");
    mkdirSync(join(inputDir, "src", "front"), { recursive: true });
    mkdirSync(join(inputDir, "src", "back"), { recursive: true });

    const pacRaw = readFileSync(join(repoRoot, "pac.at"), "utf8");
    const verMatch = /version:\s*"([^"]+)"/u.exec(pacRaw);
    const effectiveVersion = version ?? verMatch?.[1] ?? "0.1.0";
    const effectivePac = join(stage, "pac.at");
    writeFileSync(
      effectivePac,
      pacRaw.replace(/version:\s*"[^"]+"/u, `version: "${effectiveVersion}"`),
      "utf8",
    );

    cpSync(bridgeFull, join(inputDir, "auto-store-bridge"));
    cpSync(launcherFull, join(inputDir, "auto-store"));
    cpSync(join(repoRoot, "src", "front", "app.at"), join(inputDir, "src", "front", "app.at"));
    cpSync(join(repoRoot, "src", "back", "api.at"), join(inputDir, "src", "back", "api.at"));
    copyThemesDir(join(repoRoot, "vendor", "themes"), join(inputDir, "vendor", "themes"));
    copyTreeNoSymlinks(join(repoRoot, "assets", "icons"), join(inputDir, "assets", "icons"), "assets/icons");
    cpSync(effectivePac, join(inputDir, "pac.at"));

    return packagePayload({
      inputDir,
      pac: effectivePac,
      outputDir,
      emitFilemap: true,
      patchFromDir,
      os: "linux",
      arch,
      commit,
      tag,
      entrypoint: "auto-store",
      releaseNotes,
      products,
      approvals,
      packager,
    });
  } finally {
    rmSync(stage, { recursive: true, force: true });
  }
}

function main() {
  const { values } = parseArgs({
    options: {
      "output-dir": { type: "string" },
      commit: { type: "string" },
      tag: { type: "string" },
      version: { type: "string" },
      arch: { type: "string" },
      bridge: { type: "string" },
      launcher: { type: "string" },
      "patch-from-dir": { type: "string" },
      packager: { type: "string" },
      products: { type: "string" },
      approvals: { type: "string" },
      "release-notes": { type: "string" },
    },
  });
  const result = packageAutoStoreLinux({
    outputDir: values["output-dir"],
    commit: values.commit,
    tag: values.tag,
    version: values.version,
    arch: values.arch,
    bridge: values.bridge,
    launcher: values.launcher,
    patchFromDir: values["patch-from-dir"],
    packager: values.packager,
    products: values.products,
    approvals: values.approvals,
    releaseNotes: values["release-notes"],
  });
  process.stdout.write(`${JSON.stringify(result)}\n`);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  try {
    main();
  } catch (error) {
    process.stderr.write(`package-linux failed: ${error.message}\n`);
    process.exitCode = 1;
  }
}
