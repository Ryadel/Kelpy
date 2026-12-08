/**
 * Reads of one list that may overlap, such as one after an event and one after a button: what a read gives is applied
 * only if no read started after it was applied meanwhile. A read answered late never puts back an older list.
 */
export class Newest<T> {
  #started = 0;
  #applied = 0;
  readonly #apply: (value: T) => void;

  constructor(apply: (value: T) => void) {
    this.#apply = apply;
  }

  /**
   * Reads with `read` and applies what it gives, unless a newer read was applied. Should it fail, what `otherwise`
   * gives is applied the same way; without `otherwise`, the failure is thrown.
   */
  async read(read: () => Promise<T>, otherwise?: () => T): Promise<void> {
    const turn = ++this.#started;
    let value: T;
    try {
      value = await read();
    } catch (reason: unknown) {
      if (!otherwise) {
        throw reason;
      }
      value = otherwise();
    }
    if (turn < this.#applied) {
      return;
    }
    this.#applied = turn;
    this.#apply(value);
  }
}
