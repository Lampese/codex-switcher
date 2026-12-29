// Keep filenames and updater targets compatible with existing Tauri installations.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { verifyReleaseSource } from "./verify-release-source.mjs";

const builds = {
  "aarch64-apple-darwin": { dmg: [], app: ["darwin-aarch64", "darwin-aarch64-app"] },
  "x86_64-apple-darwin": { dmg: [], app: ["darwin-x86_64", "darwin-x86_64-app"] },
  "x86_64-unknown-linux-gnu": {
    AppImage: ["linux-x86_64", "linux-x86_64-appimage"],
    deb: ["linux-x86_64-deb"],
    rpm: ["linux-x86_64-rpm"],
  },
  "x86_64-pc-windows-msvc": {
    msi: ["windows-x86_64", "windows-x86_64-msi"],
    exe: ["windows-x86_64-nsis"],
  },
};

function releaseName(file, kind, target, version) {
  const name = file.replaceAll(" ", ".");
  assert.match(name, /^[\w.-]+$/, "Unexpected release filename");
  if (kind === "app") {
    // Tauri's macOS updater bundle does not include its architecture.
    assert.equal(name, "Codex.Switcher.app.tar.gz");
    const arch = target.startsWith("aarch64") ? "aarch64" : "x64";
    return `Codex.Switcher_${arch}.app.tar.gz`;
  }
  assert(name.includes(`_${version}_`) || name.includes(`-${version}-`), `Wrong version in ${file}`);
  return name;
}

function digest(file) {
  const bytes = fs.readFileSync(file);
  assert(bytes.length > 0, `Empty release artifact: ${file}`);
  return createHash("sha256").update(bytes).digest("hex");
}

export function stageBuild(bundle, out, target, identity) {
  const files = [];
  fs.mkdirSync(out, { recursive: true });
  for (const [kind, platforms] of Object.entries(builds[target])) {
    const dir = path.join(bundle, ({ app: "macos", AppImage: "appimage", exe: "nsis" })[kind] ?? kind);
    const suffix = kind === "app" ? ".app.tar.gz" : "." + kind;
    const matches = fs.readdirSync(dir).filter((name) => name.endsWith(suffix));
    assert.equal(matches.length, 1, `Expected one ${suffix} bundle in ${dir}`);
    const source = matches[0];
    const name = releaseName(source, kind, target, identity.expectedVersion);
    const copy = (ext) => {
      const staged = path.join(out, name + ext);
      fs.copyFileSync(path.join(dir, source + ext), staged);
      return digest(staged);
    };
    files.push({ kind, source, sha256: copy(""), signatureSha256: platforms.length ? copy(".sig") : null });
  }
  fs.writeFileSync(path.join(out, "build.json"), JSON.stringify({ ...identity, target, files }));
}

export function assembleRelease(root, out, identity, repo, notes) {
  const { releaseTag, releaseCommit, expectedVersion } = identity;
  const platforms = {};
  fs.mkdirSync(out);
  for (const [target, kinds] of Object.entries(builds)) {
    const dir = path.join(root, target);
    const record = JSON.parse(fs.readFileSync(path.join(dir, "build.json"), "utf8"));
    assert.equal(record.target, target);
    assert.equal(record.releaseCommit, releaseCommit);
    assert.equal(record.releaseTag, releaseTag);
    assert.equal(record.expectedVersion, expectedVersion);
    for (const [kind, keys] of Object.entries(kinds)) {
      const entry = record.files.find((file) => file.kind === kind);
      assert(entry, `Missing ${target} ${kind}`);
      const name = releaseName(entry.source, kind, target, expectedVersion);
      const check = (ext, hash) => {
        const file = path.join(dir, name + ext);
        assert.equal(digest(file), hash, `Artifact mismatch for ${name + ext}`);
        fs.copyFileSync(file, path.join(out, name + ext), fs.constants.COPYFILE_EXCL);
      };
      check("", entry.sha256);
      if (!keys.length) continue;
      check(".sig", entry.signatureSha256);
      const signature = fs.readFileSync(path.join(dir, name + ".sig"), "utf8").trim();
      assert(signature.length > 0, `Missing signature for ${name}`);
      const url = `https://github.com/${repo}/releases/download/${releaseTag}/${name}`;
      for (const key of keys) platforms[key] = { signature, url };
    }
  }
  const latest = { version: expectedVersion, notes, pub_date: new Date().toISOString(), platforms };
  fs.writeFileSync(path.join(out, "latest.json"), JSON.stringify(latest, null, 2) + "\n");
  return latest;
}

if (process.argv[1] && pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url) {
  const [mode, target] = process.argv.slice(2);
  const { RELEASE_TAG, SOURCE_SHA, GITHUB_REPOSITORY } = process.env;
  const identity = verifyReleaseSource({ root: "source", releaseTag: RELEASE_TAG });
  assert.equal(identity.releaseCommit, SOURCE_SHA, "Release tag changed during the build");
  if (mode === "stage") {
    stageBuild(`source/src-tauri/target/${target}/release/bundle`, "staged", target, identity);
  } else {
    assert.equal(mode, "assemble");
    assembleRelease("artifacts", "release", identity, GITHUB_REPOSITORY, fs.readFileSync("notes.txt", "utf8").trim());
  }
}
