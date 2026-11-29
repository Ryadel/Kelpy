import type { Action, ActionState, Message } from './api';

/** A piece of an answer as the conversation shows it: text, or the actions taken at that point. */
export type Segment = { kind: 'text'; text: string } | { kind: 'actions'; actions: Action[] };

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/**
 * A decision or a stop Kelpy refused, as its card shows it: `settled` when the action was decided already, which the
 * card's own state then shows, rather than something that went wrong.
 */
export class Refusal extends Error {
  constructor(
    message: string,
    readonly settled = false,
  ) {
    super(message);
  }
}

/**
 * What became of `action`, refused a decision because it no longer waited: the page was behind Kelpy. `answering` is
 * whether its answer is still being written.
 */
export function decisionOutcome(action: Action, answering: boolean): Refusal {
  switch (action.state) {
    case 'running':
    case 'done':
    case 'uncertain':
      return new Refusal('Already approved.', true);
    case 'failed':
      return action.started_at === null
        ? new Refusal(action.error ? `It did not run: ${action.error.replace(/\.$/, '')}.` : 'It did not run.')
        : new Refusal('Already approved.', true);
    case 'denied':
      return new Refusal('Already denied.', true);
    case 'waiting':
      return new Refusal(
        answering ? 'Kelpy did not take the decision: try again.' : 'The answer has ended: this action did not run.',
      );
  }
}

/** An answer's text with its actions where the model asked for them. Their positions count UTF-8 bytes. */
export function segments(message: Message): Segment[] {
  if (message.actions.length === 0) {
    return message.content ? [{ kind: 'text', text: message.content }] : [];
  }
  const bytes = encoder.encode(message.content);
  const pieces: Segment[] = [];
  let from = 0;
  const text = (to: number) => {
    const piece = decoder.decode(bytes.subarray(from, to)).trim();
    if (piece) {
      pieces.push({ kind: 'text', text: piece });
    }
    from = to;
  };
  for (const action of message.actions) {
    text(Math.min(Math.max(action.position, from), bytes.length));
    const last = pieces.at(-1);
    if (last?.kind === 'actions') {
      last.actions.push(action);
    } else {
      pieces.push({ kind: 'actions', actions: [action] });
    }
  }
  text(bytes.length);
  return pieces;
}

/** Whether the action is under way: waiting for approval or running. */
export const pending = (action: Action) => action.state === 'waiting' || action.state === 'running';

export const stateLabels: Record<ActionState, string> = {
  waiting: 'Waiting for approval',
  running: 'Running',
  done: 'Done',
  failed: 'Failed',
  denied: 'Denied',
  uncertain: 'Outcome uncertain',
};

/** Where a step of a plan is: not carried out yet, or as the last action that carried it out. */
export type StepState = 'pending' | ActionState;

/** The state of each step of `plan`, from the `actions` of the conversation that carried them out. */
export function stepStates(plan: Action, actions: Action[]): StepState[] {
  const states: StepState[] = (plan.plan?.steps ?? []).map(() => 'pending');
  for (const action of actions) {
    if (action.plan_step?.plan_id === plan.id && action.plan_step.step < states.length) {
      states[action.plan_step.step] = action.state;
    }
  }
  return states;
}

/** Whether the file a change wrote can be put back from its backup: the change ran and was backed up. */
export const restorable = (action: Action) => action.state === 'done' && Boolean(action.change?.backup);

/**
 * The administrator's operations as read, with those this page learned of meanwhile: an operation that ended while
 * the conversation was read keeps its end, and one that started meanwhile is kept.
 */
export function mergeOperations(read: Action[], shown: Action[]): Action[] {
  const merged = read.map((action) => {
    const known = shown.find((other) => other.id === action.id);
    return known && action.state === 'running' && known.state !== 'running' ? known : action;
  });
  const later = shown.filter((action) => !read.some((other) => other.id === action.id));
  return [...merged, ...later].sort((one, other) => one.id - other.id);
}

/** Every action of a conversation, the answers' and the administrator's, in the order they were asked for. */
export function commandLog(messages: Message[], administrator: Action[]): Action[] {
  return [...messages.flatMap((message) => message.actions), ...administrator].sort((one, other) => one.id - other.id);
}

/** The colour of a diff's line: added, removed, a hunk's header. */
export function diffLine(line: string): string {
  if (line.startsWith('+')) return 'bg-emerald-500/10 text-emerald-700 dark:text-emerald-400';
  if (line.startsWith('-')) return 'bg-red-500/10 text-red-700 dark:text-red-400';
  if (line.startsWith('@@')) return 'text-muted-foreground';
  return '';
}

/** A diff's lines, without its two header lines: the path is said apart. */
export const diffLines = (diff: string) =>
  diff.split('\n').filter((line) => line !== '' && !line.startsWith('--- ') && !line.startsWith('+++ '));

/** A note's parts, with the code between backticks marked; an unpaired backtick leaves the note as it is. */
export function codeSpans(note: string): { text: string; code: boolean }[] {
  const parts = note.split('`');
  if (parts.length % 2 === 0) {
    return [{ text: note, code: false }];
  }
  return parts.map((text, index) => ({ text, code: index % 2 === 1 })).filter((part) => part.text !== '');
}

/** A duration in milliseconds, as `< 0.1 s`, `2.4 s`, `3 min 5 s` or `1 h 2 min`: a few milliseconds tell nothing. */
export function duration(milliseconds: number): string {
  if (milliseconds < 100) {
    return '< 0.1 s';
  }
  if (milliseconds < 60_000) {
    return `${(milliseconds / 1000).toFixed(1)} s`;
  }
  return elapsed(Math.floor(milliseconds / 1000));
}

/** A time under way, in whole seconds, as `12 s`, `3 min 5 s` or `1 h 2 min`. */
export function elapsed(seconds: number): string {
  const whole = Math.max(0, seconds);
  if (whole < 60) {
    return `${whole} s`;
  }
  if (whole < 3600) {
    return `${Math.floor(whole / 60)} min ${whole % 60} s`;
  }
  return `${Math.floor(whole / 3600)} h ${Math.floor((whole % 3600) / 60)} min`;
}

/** A Unix time, in seconds, as the time of day: `14:05:09`. */
export function clock(seconds: number): string {
  return new Date(seconds * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
}
