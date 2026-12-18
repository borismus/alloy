import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { mkdtempSync, mkdirSync, writeFileSync, linkSync, existsSync, rmSync, utimesSync, lstatSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pruneTarget } from './prune-rust-target.mjs';

describe('pruneTarget', () => {
  let target;
  const old = new Date(Date.now() - 60 * 60 * 1000);

  const file = (path, { age = old } = {}) => {
    writeFileSync(path, 'x'.repeat(4096));
    utimesSync(path, age, age);
    return path;
  };

  beforeEach(() => {
    target = mkdtempSync(join(tmpdir(), 'prune-rust-target-'));
    const session = join(target, 'debug/incremental/my_crate-3abc/s-new-xyz');
    mkdirSync(session, { recursive: true });
    mkdirSync(join(target, 'debug/deps'), { recursive: true });
  });

  afterEach(() => rmSync(target, { recursive: true, force: true }));

  it('removes only objects orphaned by earlier incremental sessions', () => {
    const deps = join(target, 'debug/deps');
    const session = join(target, 'debug/incremental/my_crate-3abc/s-new-xyz');

    // Current build: object hard-linked into the live session, plus an older
    // session's name for the same unchanged unit.
    const live = file(join(session, 'cgu1.o'));
    linkSync(live, join(deps, 'my_crate-0123456789abcdef.cgu1.new.rcgu.o'));
    linkSync(live, join(deps, 'my_crate-0123456789abcdef.cgu1.old.rcgu.o'));
    // Discarded sessions: no link into incremental/, one object under two names.
    const stale = file(join(deps, 'my_crate-0123456789abcdef.cgu2.old.rcgu.o'));
    const staleAlias = join(deps, 'my_crate-0123456789abcdef.cgu2.older.rcgu.o');
    linkSync(stale, staleAlias);
    const staleBytes = lstatSync(stale).blocks * 512;
    // Written moments ago by a build that may still be running.
    const fresh = file(join(deps, 'my_crate-0123456789abcdef.cgu3.new.rcgu.o'), { age: new Date() });
    // Dependency compiled without incremental: never touched.
    const dep = file(join(deps, 'serde-fedcba9876543210.serde.abc-cgu.0.rcgu.o'));

    const result = pruneTarget(target);

    expect(existsSync(stale)).toBe(false);
    expect(existsSync(staleAlias)).toBe(false);
    expect(existsSync(join(deps, 'my_crate-0123456789abcdef.cgu1.new.rcgu.o'))).toBe(true);
    expect(existsSync(join(deps, 'my_crate-0123456789abcdef.cgu1.old.rcgu.o'))).toBe(true);
    expect(existsSync(fresh)).toBe(true);
    expect(existsSync(dep)).toBe(true);
    expect(result.files).toBe(2);
    expect(result.bytes).toBe(staleBytes);
  });

  it('ignores a missing target dir', () => {
    expect(pruneTarget(join(target, 'nope'))).toEqual({ files: 0, bytes: 0 });
  });
});
