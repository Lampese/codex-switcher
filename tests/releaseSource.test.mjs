import assert from "node:assert/strict";
import test from "node:test";
import fs from "node:fs";
import path from "node:path";
import { parseReleaseTag, verifyReleaseSource } from "../scripts/verify-release-source.mjs";

const root = path.resolve(import.meta.dirname, "..");
const embeddedVersion = JSON.parse(fs.readFileSync(path.join(root, "package.json"), "utf8")).version;
const releaseTag = `v${embeddedVersion}`;

test("release source verification accepts a matching immutable tag and embedded versions", () => {
  const gitCalls = [];
  const result = verifyReleaseSource({
    root,
    releaseTag,
    runGit: (args) => {
      gitCalls.push(args);
      return "release-commit";
    },
  });

  assert.deepEqual(gitCalls, [
    ["rev-parse", "HEAD"],
    ["rev-parse", "--verify", `refs/tags/${releaseTag}^{commit}`],
  ]);
  assert.deepEqual(result, {
    checkedOutCommit: "release-commit",
    releaseCommit: "release-commit",
    releaseTag,
    expectedVersion: embeddedVersion,
  });
});

test("release source verification rejects a branch-like or mismatched ref before a build", () => {
  assert.throws(() => parseReleaseTag("main"), /existing semantic-version tag/);
  assert.throws(
    () => verifyReleaseSource({ root, releaseTag: "v999.999.999", runGit: () => "release-commit" }),
    /Embedded release version 999\.999\.999 does not match/,
  );
});

import { execFileSync } from "node:child_process";
import os from "node:os";
import { stageBuild, assembleRelease } from "../scripts/release-assets.mjs";

function temporaryRoot(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "switcher-tag-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test("both tag types identify one exact commit, including in a historical checkout", (t) => {
  const repo = temporaryRoot(t);
  const git = (...args) => execFileSync("git", ["-c", "user.name=Fixture", "-c", "user.email=fixture@localhost",
    "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false", ...args], { cwd: repo, encoding: "utf8" }).trim();
  fs.mkdirSync(path.join(repo, "src-tauri"));
  const files = ["package.json", "src-tauri/Cargo.lock", "src-tauri/Cargo.toml", "src-tauri/tauri.conf.json"];
  for (const file of files) fs.copyFileSync(path.join(root, file), path.join(repo, file));
  git("init", "-q");
  git("add", ".");
  git("commit", "-qm", "fixture");
  const verify = () => verifyReleaseSource({ root: repo, releaseTag });
  assert.throws(verify, /not available/);
  git("tag", releaseTag);
  const commit = verify().releaseCommit;
  git("tag", "-fa", releaseTag, "-m", "fixture");
  assert.equal(verify().releaseCommit, commit);
  git("commit", "--allow-empty", "-qm", "unrelated");
  assert.throws(verify, /does not match/);
  git("checkout", "-q", "--detach", commit);
  for (const file of files) {
    const name = path.join(repo, file);
    const contents = fs.readFileSync(name, "utf8");
    fs.writeFileSync(name, contents.replaceAll(embeddedVersion, "999.9.9"));
    assert.throws(verify, /Embedded release version/);
    fs.writeFileSync(name, contents);
  }
  assert.equal(verify().releaseCommit, commit);
});

test("release staging binds every installer and updater entry to the pinned version", (t) => {
  const dir = temporaryRoot(t);
  const identity = { releaseTag: "v1.2.3", expectedVersion: "1.2.3", releaseCommit: "same-commit" };
  const builds = {
    "x86_64-apple-darwin": ["macos/Codex Switcher.app.tar.gz", "dmg/Codex Switcher_1.2.3_x64.dmg"],
    "aarch64-apple-darwin": ["macos/Codex Switcher.app.tar.gz", "dmg/Codex Switcher_1.2.3_aarch64.dmg"],
    "x86_64-pc-windows-msvc": ["nsis/Codex Switcher_1.2.3_x64-setup.exe", "msi/Codex Switcher_1.2.3_x64_en-US.msi"],
    "x86_64-unknown-linux-gnu": ["appimage/Codex Switcher_1.2.3_amd64.AppImage", "deb/Codex Switcher_1.2.3_amd64.deb", "rpm/Codex Switcher-1.2.3-1.x86_64.rpm"],
  };
  for (const [target, names] of Object.entries(builds)) {
    const bundle = path.join(dir, "input", target);
    for (const file of names) {
      const dest = path.join(bundle, file);
      fs.mkdirSync(path.dirname(dest), { recursive: true });
      fs.writeFileSync(dest, file);
      if (!file.endsWith(".dmg")) fs.writeFileSync(dest + ".sig", "signature");
    }
    assert.throws(() => stageBuild(bundle, path.join(dir, "wrong", target), target,
      { ...identity, expectedVersion: "0.0.1" }), /Wrong version/);
    stageBuild(bundle, path.join(dir, target), target, identity);
  }
  const output = path.join(dir, "verified");
  const manifest = assembleRelease(dir, output, identity, "org/repo", "note");
  assert.equal(manifest.version, "1.2.3");
  assert.equal(Object.keys(manifest.platforms).length, 11);
  assert.equal(fs.readdirSync(output).length, 17);
  for (const { url, signature } of Object.values(manifest.platforms)) {
    assert(url.startsWith("https://github.com/org/repo/releases/download/v1.2.3/"));
    assert(fs.existsSync(path.join(output, path.basename(url))));
    assert.equal(signature, "signature");
  }
  assert.throws(() => assembleRelease(dir, path.join(dir,"moved"), { ...identity, releaseCommit:"moved" }, "org/repo", "note"));
  fs.writeFileSync(path.join(dir, "x86_64-apple-darwin", "Codex.Switcher_x64.app.tar.gz"), "other build");
  assert.throws(() => assembleRelease(dir, path.join(dir, "edited"), identity, "org/repo", "note"), /Artifact mismatch/);
});
