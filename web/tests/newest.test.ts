import { describe, expect, test } from 'bun:test';
import { Newest } from '../src/lib/newest';

/** A read answered when `answer` is called. */
function pending<T>() {
  let answer!: (value: T) => void;
  let fail!: (reason: unknown) => void;
  const promise = new Promise<T>((resolve, reject) => {
    answer = resolve;
    fail = reject;
  });
  return { read: () => promise, answer, fail };
}

describe('overlapping reads of a list', () => {
  test('a read answered late does not put back an older list', async () => {
    let shown: string[] = [];
    const newest = new Newest<string[]>((value) => (shown = value));
    const older = pending<string[]>();
    const newer = pending<string[]>();
    const first = newest.read(older.read);
    const second = newest.read(newer.read);
    newer.answer(['a', 'b']);
    await second;
    older.answer(['a']);
    await first;
    expect(shown).toEqual(['a', 'b']);
  });

  test('reads answered in order are each applied', async () => {
    const shown: string[][] = [];
    const newest = new Newest<string[]>((value) => shown.push(value));
    await newest.read(async () => ['a']);
    await newest.read(async () => []);
    expect(shown).toEqual([['a'], []]);
  });

  test('a failed read applies its fallback only if nothing newer was applied', async () => {
    let shown: string[] = ['a', 'b'];
    const newest = new Newest<string[]>((value) => (shown = value));
    const failing = pending<string[]>();
    const first = newest.read(failing.read, () => ['a']);
    await newest.read(async () => ['a', 'b', 'c']);
    failing.fail(new Error('offline'));
    await first;
    expect(shown).toEqual(['a', 'b', 'c']);

    await newest.read(() => Promise.reject(new Error('offline')), () => ['c']);
    expect(shown).toEqual(['c']);
    await expect(newest.read(() => Promise.reject(new Error('offline')))).rejects.toThrow('offline');
  });
});
