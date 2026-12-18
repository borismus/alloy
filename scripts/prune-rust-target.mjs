#!/usr/bin/env node
// Deletes Rust object files left behind by earlier incremental builds.
//
// On macOS, debug builds keep each codegen unit's object file
// (`<crate>-<hash>.<cgu>.<session>.rcgu.o`) in target/<profile>/deps so the
// binary's debug info can point at it. Every incremental rebuild writes a
// fresh set, and nothing ever deletes the old one: rustc garbage-collects its
// own incremental sessions but not these copies, so a busy target dir grows
// by gigabytes a day.
//
// The current build's objects are hard links of files in the live incremental
// session, so an object whose inode appears nowhere under incremental/ belongs
// to a session rustc has already discarded. Only crates built incrementally
// (our own path crates) are considered; dependencies are compiled once and
// their objects stay. Objects younger than MIN_AGE_MS are kept so a build
// running in parallel is never touched.
//
// Usage: node scripts/prune-rust-target.mjs <target-dir>...
import { lstatSync, readdirSync, rmSync, existsSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const MIN_AGE_MS = 10 * 60 * 1000;

function walkInodes(dir, inodes) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) walkInodes(path, inodes);
    else inodes.add(lstatSync(path).ino);
  }
}

/** Prunes one profile dir (e.g. target/debug). Returns { files, bytes } removed. */
export function pruneProfile(profileDir, now = Date.now()) {
  const incremental = join(profileDir, 'incremental');
  const deps = join(profileDir, 'deps');
  const removed = { files: 0, bytes: 0 };
  if (!existsSync(incremental) || !existsSync(deps)) return removed;

  const live = new Set();
  const incrementalCrates = new Set();
  for (const entry of readdirSync(incremental, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue;
    incrementalCrates.add(entry.name.replace(/-[^-]+$/, ''));
    walkInodes(join(incremental, entry.name), live);
  }

  // Old sessions hard-link unchanged objects under several names; an inode's
  // space is freed only once every one of its names is gone.
  const unlinked = new Map(); // ino -> { links, names, bytes }
  for (const name of readdirSync(deps)) {
    if (!name.endsWith('.rcgu.o')) continue;
    if (!incrementalCrates.has(name.split('-')[0])) continue;
    const path = join(deps, name);
    const st = lstatSync(path);
    if (live.has(st.ino) || now - st.mtimeMs < MIN_AGE_MS) continue;
    rmSync(path);
    removed.files += 1;
    const seen = unlinked.get(st.ino) ?? { links: st.nlink, names: 0, bytes: st.blocks * 512 };
    seen.names += 1;
    unlinked.set(st.ino, seen);
  }
  for (const { links, names, bytes } of unlinked.values()) {
    if (names >= links) removed.bytes += bytes;
  }
  return removed;
}

/** Prunes every profile dir directly under a cargo target dir. */
export function pruneTarget(targetDir, now = Date.now()) {
  const total = { files: 0, bytes: 0 };
  if (!existsSync(targetDir)) return total;
  for (const entry of readdirSync(targetDir, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue;
    const r = pruneProfile(join(targetDir, entry.name), now);
    total.files += r.files;
    total.bytes += r.bytes;
  }
  return total;
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) {
  for (const dir of process.argv.slice(2)) {
    try {
      const { files, bytes } = pruneTarget(dir);
      if (files) console.error(`pruned ${files} stale object files (${(bytes / 1e9).toFixed(1)} GB) from ${dir}`);
    } catch (err) {
      // Never block a build on cleanup.
      console.error(`prune-rust-target: skipped ${dir}: ${err.message}`);
    }
  }
}
