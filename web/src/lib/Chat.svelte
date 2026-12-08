<script lang="ts">
  import { tick, untrack } from 'svelte';
  import { slide } from 'svelte/transition';
  import ArrowDownIcon from '@lucide/svelte/icons/arrow-down';
  import ArrowUpIcon from '@lucide/svelte/icons/arrow-up';
  import CheckIcon from '@lucide/svelte/icons/check';
  import CopyIcon from '@lucide/svelte/icons/copy';
  import * as Alert from '$lib/components/ui/alert';
  import { Badge } from '$lib/components/ui/badge';
  import { Button } from '$lib/components/ui/button';
  import ActionCard from './ActionCard.svelte';
  import CommandLog from './CommandLog.svelte';
  import Composer from './Composer.svelte';
  import Differences from './Differences.svelte';
  import Markdown from './Markdown.svelte';
  import MessageImages from './MessageImages.svelte';
  import PlanCard from './PlanCard.svelte';
  import LoreBand from './LoreBand.svelte';
  import Waiting from './Waiting.svelte';
  import Welcome from './Welcome.svelte';
  import { connection, usable } from './connection.svelte';
  import { loadDraft, saveDraft } from './drafts';
  import { Refusal, commandLog, decisionOutcome, mergeOperations, pending, segments, stepStates } from './actions';
  import { copyText } from './clipboard';
  import { hasCallouts } from './explanations';
  import { sentMessages } from './history';
  import { splitImages } from './images';
  import type { ComposerImage, Outgoing } from './Composer.svelte';
  import { advance, revealed } from './reveal';
  import { Newest } from './newest';
  import {
    ApiError,
    cancelAnswer,
    decideAction,
    revokeAlways,
    stopAction,
    describe,
    fetchConversation,
    fetchDifferences,
    followAnswer,
    sendMessage,
    setModes,
    unqueueMessage,
    Unreachable,
    type Action,
    type AnswerEvent,
    type Approval,
    type ChatEvent,
    type Difference,
    type Message,
    type Modes,
    type QueuedMessage,
    type Session,
  } from './api';

  interface Props {
    session: Session;
    /** A first message, written before the conversation existed: it is sent as soon as the conversation opens. */
    start: Outgoing | null;
    onStarted: () => void;
    /** Called with the conversation as changed here, such as its explanations. */
    onChanged: (session: Session) => void;
    onOpenProvider: () => void;
    /** The Command log panel is open. */
    log: boolean;
    onCloseLog: () => void;
  }

  let { session, start, onStarted, onChanged, onOpenProvider, log, onCloseLog }: Props = $props();

  let messages = $state<Message[]>([]);
  /** The operations the administrator asked for in this conversation, such as putting a file back. */
  let administrator = $state<Action[]>([]);
  /** What Kelpy changed on the server and was changed outside it since, not settled yet. */
  let differences = $state<Difference[]>([]);
  /** Its reads, after an event or a button: one answered late does not put back an older list. */
  const differencesRead = new Newest<Difference[]>((read) => (differences = read));
  /** The last message summarised for the model, if the older messages are. */
  let summarisedThrough = $state<number | null>(null);
  let loaded = $state(false);
  /** An answer is being written, by this page or by an earlier one. */
  let running = $state(false);
  /** The messages waiting for the answer being written, oldest first: Kelpy reads them at its next step. */
  let queued = $state<QueuedMessage[]>([]);
  /**
   * The messages that showed in Kelpy's list of those waiting, in any conversation: Kelpy numbers them in order, and
   * a message's reply comes after its own list, so the reply to sending one already listed is older than the list.
   */
  const listed = new Set<number>();
  let draft = $state('');
  /** Follow the conversation, and are set at once when the user changes them. */
  let explanations = $derived(session.explanations);
  let access = $derived(session.access);
  let approval = $derived(session.approval);
  let error = $state<{ text: string; provider: boolean } | null>(null);
  /** Why answers ended early, as reported while this page watched them. */
  let endings = $state<Record<number, string>>({});
  let scroller = $state<HTMLElement | null>(null);
  /** The messages inside the scroller: their growth is followed. */
  let content = $state<HTMLElement | null>(null);
  /**
   * The view keeps the end of the conversation in sight as it grows, until the user scrolls up; back at the end, or
   * sending a message, it follows again.
   */
  let following = $state(true);
  /** The answer whose text is being revealed, and how many of its characters arrived are shown. */
  let reveal = $state<{ id: number; shown: number } | null>(null);
  /** The answers whose explanation panels are closed. */
  let closedExplanations = $state<Record<number, boolean>>({});
  /** The message just copied, for its button to say so. */
  let copied = $state<number | null>(null);
  /** The animation frame revealing it, and when the last one ran. */
  let frame = 0;
  let frameAt = 0;
  let composer = $state<Composer | null>(null);
  let listening: AbortController | null = null;
  /** Counts the loads, so that only the latest one shows. */
  let loads = 0;
  /** How soon the stream of an answer that dropped before its end is followed again. */
  const RESUME_AFTER = 2_000;
  let resuming: ReturnType<typeof setTimeout> | undefined;

  /** The images to show with the next message, uploaded already. */
  let images = $state<ComposerImage[]>([]);

  /** What Up and Down bring back in the message box: this conversation's messages, as written. */
  const sent = $derived(
    sentMessages(messages.map((message) => ({ role: message.role, content: splitImages(message.content).text }))),
  );

  /** The administrator's messages, numbered from 1, with what the bar and the rail show of each. */
  const yours = $derived(
    messages
      .filter((message) => message.role === 'user')
      .map((message, index) => ({ id: message.id, number: index + 1, text: sentText(message) })),
  );
  const lastSent = $derived(yours.at(-1));

  /** Where each of the administrator's messages is in the conversation, from 0 (top) to 1 (end), for the rail. */
  let marks = $state<{ id: number; at: number }[]>([]);
  /** The administrator's message whose turn is at the top of the view. */
  let here = $state<number | null>(null);
  /** Whether the last message sent is above the view: the bar shows it. */
  let lastAbove = $state(false);
  /** Whether the conversation is taller than its view: the rail shows only then. */
  let scrolls = $state(false);
  /** The rail's mark under the pointer or the focus, whose message shows beside it. */
  let pointed = $state<number | null>(null);

  /** Before its first message a conversation shows the welcome, with the message box in the middle. */
  const empty = $derived(loaded && messages.length === 0 && !running);

  /** Every action of the conversation, the answers' and the administrator's, in order: the Command log. */
  const actions = $derived(commandLog(messages, administrator));
  /** An action waits for the administrator's decision. */
  const waitingApproval = $derived(actions.some((action) => action.state === 'waiting'));

  /** The first message the model reads as it is, after the summarised ones: the marker goes above it. */
  const firstUnsummarised = $derived(
    summarisedThrough === null ? null : (messages.find((message) => message.id > summarisedThrough!)?.id ?? null),
  );

  const statusLabels: Partial<Record<Message['status'], string>> = {
    interrupted: 'Incomplete',
    failed: 'Failed',
    refused: 'Declined',
  };

  /**
   * Reloading the list gives every conversation a new object: the conversation is reloaded only when its id changes,
   * or each reload would restart the answer being followed.
   */
  const sessionId = $derived(session.id);

  /** The administrator's likely next message, written by Kelpy after the answer `after`. */
  let suggestion = $state<{ after: number; text: string } | null>(null);
  /** Shown while that answer is still the last message and no other is being written. */
  const suggested = $derived(
    suggestion !== null && !running && messages.at(-1)?.id === suggestion.after ? suggestion.text : null,
  );

  $effect(() => {
    const id = sessionId;
    messages = [];
    administrator = [];
    summarisedThrough = null;
    suggestion = null;
    queued = [];
    endings = {};
    error = null;
    loaded = false;
    stopRevealing();
    draft = untrack(() => loadDraft(id));
    images = [];
    void load(id);
    return () => {
      listening?.abort();
      clearTimeout(resuming);
      stopRevealing();
    };
  });

  // Declared after the effect above, which puts each conversation's own text in the box first.
  $effect(() => saveDraft(sessionId, draft));

  // Back after missing some changes: an answer may have started or ended meanwhile. One followed here reports
  // its end by itself.
  $effect(() => {
    if (connection.resumed > 0) {
      untrack(() => !listening && void load(session.id));
    }
  });

  /** An error to show above the message box; the page already says when Kelpy cannot be reached. */
  function report(reason: unknown, provider = false) {
    error = reason instanceof Unreachable ? null : { text: describe(reason), provider };
  }

  async function load(id: number) {
    const number = ++loads;
    try {
      const conversation = await fetchConversation(id);
      if (id !== session.id || number !== loads) {
        return;
      }
      messages = conversation.messages;
      administrator = mergeOperations(conversation.administrator_actions, administrator);
      summarisedThrough = conversation.summarised_through;
      // An answer this page follows is under way, whatever the copy read before it started says.
      running = listening !== null || conversation.running;
      queued = conversation.queued;
      loaded = true;
      void refreshDifferences();
      if (start !== null && messages.length === 0 && !running) {
        // Sent in the same step as `loaded`, so the welcome never shows in between.
        draft = start.text;
        images = start.images;
        onStarted();
        await send();
        return;
      }
      await scrollToEnd(true);
      // An answer started by another page or before a reload: follow it until it ends.
      if (running && !listening) {
        await follow(id);
      }
    } catch (reason: unknown) {
      report(reason);
    }
  }

  /** Follows the answer being written, started elsewhere. */
  async function follow(id: number) {
    if (!(await listen((signal) => followAnswer(id, apply, signal)))) {
      // It ended before following started: the conversation loaded holds its text so far, not its final one.
      const ended = await fetchConversation(id);
      if (id === session.id && !listening) {
        messages = ended.messages;
        summarisedThrough = ended.summarised_through;
      }
    }
  }

  /**
   * An answer started or ended in some conversation, told by Kelpy's events. One this page sends or follows reaches
   * it through its own stream; another one in this conversation, sent by another page or interface, is followed.
   */
  export function receive(event: AnswerEvent) {
    const id = session.id;
    if (event.session_id !== id || listening) {
      return;
    }
    if (!loaded) {
      // The load under way may have read the conversation before the change.
      void load(id);
      return;
    }
    if (event.type === 'answer_started') {
      keepMessage(event.user);
      keepMessage(event.answer);
      void scrollToEnd(true);
      follow(id).catch(report);
    } else {
      apply({ ...event, type: 'done' });
    }
  }

  /**
   * The messages waiting for the answer in some conversation changed: this conversation's show, and those that went
   * back to the administrator unsent, as the answer stopped or failed, are put back in the message box. Returns
   * whether the conversation is this one: another one's messages given back go to its own box.
   */
  export function receiveQueue(event: {
    session_id: number;
    queued: QueuedMessage[];
    returned: QueuedMessage[];
  }): boolean {
    for (const message of [...event.queued, ...event.returned]) {
      listed.add(message.id);
    }
    if (event.session_id !== session.id) {
      return false;
    }
    queued = event.queued;
    for (const message of event.returned) {
      giveBack(message.content);
    }
    return true;
  }

  /**
   * Shows a message waiting, unless Kelpy listed it already: the reply to sending it and its event may come in any
   * order, and once listed, Kelpy's lists say where it is, even taken by the answer.
   */
  function keepQueued(message: QueuedMessage) {
    if (!listed.has(message.id) && !queued.some((other) => other.id === message.id)) {
      queued.push(message);
    }
  }

  /** Puts a message not sent back in the box, after what is written there, with its images. */
  function giveBack(content: string) {
    const written = splitImages(content);
    if (written.text !== '') {
      draft = draft.trim() === '' ? written.text : `${draft.trimEnd()}\n\n${written.text}`;
    }
    const names = new Set(images.map((image) => image.name));
    images = [...images, ...written.images.filter((image) => !names.has(image.name)).map(({ name }) => ({ name }))];
  }

  /** Takes back a message waiting: it comes back in the box through Kelpy's event, unless the answer took it. */
  async function takeBack(message: QueuedMessage) {
    try {
      await unqueueMessage(session.id, message.id);
    } catch (reason: unknown) {
      if (!(reason instanceof ApiError && reason.code === 'not_queued')) {
        report(reason);
      }
    }
  }

  /** Suggestions were turned off: the one shown goes, and Tab no longer takes it. */
  export function dropSuggestion() {
    suggestion = null;
  }

  /** Kelpy suggested the administrator's next message in some conversation: one for this conversation is kept. */
  export function receiveSuggestion(event: { session_id: number; after: number; text: string }) {
    if (event.session_id === session.id) {
      suggestion = { after: event.after, text: event.text };
    }
  }

  /** An operation of the administrator in some conversation started or ended: one in this conversation is shown. */
  export function receiveAction(action: Action) {
    if (action.session_id !== session.id) {
      return;
    }
    const index = administrator.findIndex((other) => other.id === action.id);
    if (index >= 0) {
      administrator[index] = action;
    } else {
      administrator.push(action);
    }
  }

  /** Reads again the changes made outside Kelpy. */
  export async function refreshDifferences() {
    try {
      await differencesRead.read(fetchDifferences);
    } catch {
      // The conversation stays usable; the next change or check reads them again.
    }
  }

  /** Shows a message as it is now, in its place or at the end. */
  function keepMessage(message: Message) {
    const index = messages.findIndex((other) => other.id === message.id);
    if (index >= 0) {
      messages[index] = message;
    } else {
      messages.push(message);
    }
  }

  /** What a message sent shows in one line: its text, or its images when it has no text. */
  function sentText(message: Message): string {
    const written = splitImages(message.content);
    if (written.text !== '') {
      return written.text;
    }
    return written.images.length === 1 ? 'An image' : `${written.images.length} images`;
  }

  /** The bubbles of the administrator's messages, in order. */
  function bubbles(): HTMLElement[] {
    return content ? [...content.querySelectorAll<HTMLElement>('[data-sent]')] : [];
  }

  /** Where the view is among the administrator's messages: the one of the turn at the top, the last one's place. */
  function locate() {
    if (!scroller) {
      return;
    }
    const top = scroller.getBoundingClientRect().top;
    const all = bubbles();
    const above = all.filter((bubble) => bubble.getBoundingClientRect().top - top <= 40);
    const turn = above.at(-1) ?? all.at(0);
    here = turn ? Number(turn.dataset.sent) : null;
    const last = all.at(-1);
    lastAbove = last !== undefined && last.getBoundingClientRect().bottom - top < 8;
    scrolls = scroller.scrollHeight > scroller.clientHeight;
  }

  /** Each of the administrator's messages placed on the rail, as tall as the conversation. */
  function measure() {
    if (!content) {
      return;
    }
    const page = content.getBoundingClientRect();
    marks = bubbles().map((bubble) => ({
      id: Number(bubble.dataset.sent),
      at: (bubble.getBoundingClientRect().top - page.top) / page.height,
    }));
    locate();
  }

  /** Brings the administrator's message `id` to the top of the view; the view stops following the end. */
  function goTo(id: number) {
    const bubble = content?.querySelector<HTMLElement>(`[data-sent="${id}"]`);
    if (!scroller || !bubble) {
      return;
    }
    following = false;
    const offset = bubble.getBoundingClientRect().top - scroller.getBoundingClientRect().top;
    scroller.scrollTo({ top: scroller.scrollTop + offset - 12 });
  }

  /** Shows the end of the conversation if the view follows it; `always` makes it follow again. */
  async function scrollToEnd(always = false) {
    if (always) {
      following = true;
    }
    await tick();
    if (following && scroller) {
      scroller.scrollTop = scroller.scrollHeight;
    }
  }

  /** Where the view was at the last scroll: one further up is the user's doing. */
  let lastTop = 0;

  /**
   * Whether the view follows the end, as the user left it: it stops when they scroll up, and follows again at the end.
   * Content that grew between the view following it and this event leaves the view above the end without anyone
   * scrolling up (a tall card or text at once): that stops nothing.
   */
  function scrolled() {
    if (!scroller) {
      return;
    }
    if (scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 40) {
      following = true;
    } else if (scroller.scrollTop < lastTop) {
      following = false;
    }
    lastTop = scroller.scrollTop;
    locate();
  }

  // Whatever makes the conversation taller, or its view shorter: text, an action card, an output opened, the message
  // box growing.
  $effect(() => {
    if (!scroller || !content) {
      return;
    }
    const view = scroller;
    const observer = new ResizeObserver(() => {
      if (following) {
        view.scrollTop = view.scrollHeight;
      }
      measure();
    });
    observer.observe(content);
    observer.observe(view);
    return () => observer.disconnect();
  });

  function apply(event: ChatEvent) {
    switch (event.type) {
      case 'user':
      case 'started':
        // A followed answer is already listed, with the text saved so far: the event brings it up to date.
        keepMessage(event.message);
        break;
      case 'delta': {
        const answer = messages.at(-1);
        if (answer?.role === 'assistant') {
          if (reveal?.id !== answer.id) {
            reveal = { id: answer.id, shown: answer.content.length };
          }
          answer.content += event.text;
          startRevealing();
        }
        break;
      }
      case 'action': {
        // The text before an action is whole: it shows before the action's card.
        stopRevealing();
        const actions = messages.find((message) => message.id === event.action.message_id)?.actions;
        const index = actions?.findIndex((action) => action.id === event.action.id) ?? -1;
        if (index >= 0) {
          actions![index] = event.action;
        } else {
          actions?.push(event.action);
        }
        break;
      }
      case 'done': {
        stopRevealing();
        const index = messages.findIndex((message) => message.id === event.message.id);
        if (index >= 0) {
          messages[index] = event.message;
        }
        summarisedThrough = event.summarised_through;
        if (event.error && event.message.status !== 'complete') {
          endings[event.message.id] = event.error;
        }
        break;
      }
    }
    void scrollToEnd(event.type === 'user');
  }

  async function send() {
    const content = draft.trim();
    const shown = images;
    if (!content && shown.length === 0) {
      return;
    }
    error = null;
    draft = '';
    images = [];
    const id = session.id;
    const names = shown.map((image) => image.name);
    // Once Kelpy has stored the message, or queued it, it is Kelpy's: giving it back to the box would send it twice.
    let stored = false;
    const sending = new AbortController();
    try {
      if (running) {
        // The message waits for the answer this page follows already.
        await sendMessage(
          id,
          content,
          names,
          (event) => {
            stored = true;
            if (event.type === 'queued') {
              if (id === session.id) {
                keepQueued(event.message);
              }
              return;
            }
            // The answer ended meanwhile, and the message started the next one: followed as any other.
            apply(event);
            sending.abort();
            if (id === session.id && !listening) {
              follow(id).catch(report);
            }
          },
          sending.signal,
        );
      } else {
        await listen((signal) =>
          sendMessage(
            id,
            content,
            names,
            (event) => {
              stored ||= event.type === 'user';
              apply(event);
            },
            signal,
          ),
        );
      }
    } catch (reason: unknown) {
      if (sending.signal.aborted) {
        return;
      }
      if (!stored && id === session.id) {
        draft = content;
        images = shown;
      } else if (!stored) {
        saveDraft(id, content);
      }
      // Stopped before it was sent, such as while its images were read: back in the box, nothing to report.
      if (reason instanceof ApiError && reason.code === 'stopped') {
        return;
      }
      report(reason, reason instanceof ApiError && ['not_configured', 'missing_key', 'not_signed_in'].includes(reason.code));
    }
  }

  /**
   * Runs `stream`, the events of one answer and of those going on after it, while this page shows the conversation.
   * Leaving the conversation aborts it: the answer goes on, on the server. A stream that drops before the answer's
   * end, such as when the network changes, is followed again. Returns whether the stream ran to its end.
   */
  async function listen(stream: (signal: AbortSignal) => Promise<void>): Promise<boolean> {
    const controller = new AbortController();
    const id = session.id;
    listening = controller;
    running = true;
    let ended = false;
    try {
      await stream(controller.signal);
      return true;
    } catch (reason: unknown) {
      // Leaving the conversation, or the answer ending just before following started, are not errors.
      ended = reason instanceof ApiError && reason.code === 'not_running';
      if (controller.signal.aborted || ended) {
        return false;
      }
      throw reason;
    } finally {
      if (listening === controller) {
        listening = null;
        running = false;
        if (!controller.signal.aborted && !ended && messages.at(-1)?.status === 'streaming') {
          resume(id);
        }
      }
    }
  }

  /** Follows again, soon, the answer whose stream dropped before its end, unless something else follows it by then. */
  function resume(id: number) {
    clearTimeout(resuming);
    running = true;
    resuming = setTimeout(() => {
      if (id === session.id && !listening) {
        running = false;
        follow(id).catch(report);
      }
    }, RESUME_AFTER);
  }

  async function stop() {
    try {
      await cancelAnswer(session.id);
    } catch (reason: unknown) {
      report(reason);
    }
  }

  /** Changes a mode of the conversation, shown at once and put back if Kelpy refuses. */
  async function change(modes: Partial<Modes>, show: (modes: Modes) => void) {
    const before: Modes = { explanations, access, approval };
    show({ ...before, ...modes });
    try {
      onChanged(await setModes(session.id, modes));
    } catch (reason: unknown) {
      show(before);
      report(reason);
    }
  }

  const changeExplanations = (on: boolean) => change({ explanations: on }, (modes) => (explanations = modes.explanations));
  const changeAccess = (chosen: Session['access']) => change({ access: chosen }, (modes) => (access = modes.access));
  const changeApproval = (chosen: Approval) => change({ approval: chosen }, (modes) => (approval = modes.approval));

  /** Revokes "Always approve" for a kind of risk: its commands ask again. */
  async function revoke(risk: string) {
    try {
      onChanged(await revokeAlways(session.id, risk));
    } catch (reason: unknown) {
      report(reason);
    }
  }

  async function decide(action: Action, decision: 'approve' | 'deny', switchTo?: Approval, always = false) {
    try {
      await decideAction(session.id, action.id, decision, switchTo, always);
      if (switchTo) {
        approval = switchTo;
      }
    } catch (reason: unknown) {
      throw await refused(reason, action.id, 'not_waiting');
    }
  }

  /** Stops one action running; the answer goes on. */
  async function stopOne(action: Action) {
    try {
      await stopAction(session.id, action.id);
    } catch (reason: unknown) {
      throw await refused(reason, action.id, 'not_running');
    }
  }

  /**
   * What the card of the action `id` shows when Kelpy refused a decision or a stop on it. Refused as `code`, the page
   * was behind Kelpy (its answer stream dropped, a request sent twice): what became of the action is read from Kelpy,
   * and the conversation is read again.
   */
  async function refused(reason: unknown, id: number, code: string): Promise<Refusal> {
    if (!(reason instanceof ApiError && reason.code === code)) {
      return new Refusal(
        reason instanceof Unreachable ? 'Kelpy cannot be reached: try again once it can.' : describe(reason),
      );
    }
    const conversationId = session.id;
    try {
      const conversation = await fetchConversation(conversationId);
      void load(conversationId);
      const action = conversation.messages.flatMap((message) => message.actions).find((other) => other.id === id);
      return action ? decisionOutcome(action, conversation.running) : new Refusal(describe(reason));
    } catch {
      return new Refusal(describe(reason));
    }
  }

  /** An answer still being written shows the waiting hint while nothing else moves: no text yet after its last
   * action, and no action under way. */
  function thinking(message: Message): boolean {
    if (message.status !== 'streaming' || message.actions.some(pending)) {
      return false;
    }
    return segments(shown(message)).at(-1)?.kind !== 'text';
  }

  /** Whether an answer holds explanations shown as callouts: those after a command are tabs of its code block. */
  const explained = (message: Message) => hasCallouts(message.content);

  /** Copies a message as written: an answer in Markdown. */
  async function copyMessage(message: Message) {
    if (await copyText(message.content)) {
      copied = message.id;
      setTimeout(() => {
        if (copied === message.id) {
          copied = null;
        }
      }, 2000);
    }
  }

  /** `message` as shown: an answer being revealed only with its text shown so far, settled. */
  function shown(message: Message): Message {
    if (reveal?.id !== message.id || message.status !== 'streaming') {
      return message;
    }
    return { ...message, content: revealed(message.content, reveal.shown) };
  }

  /** Reveals the answer's text that arrived, a few words a frame, until all of it shows. */
  function startRevealing() {
    if (frame === 0) {
      frameAt = performance.now();
      frame = requestAnimationFrame(revealMore);
    }
  }

  function revealMore(now: number) {
    frame = 0;
    const answer = reveal && messages.find((message) => message.id === reveal!.id);
    if (!reveal || !answer) {
      return;
    }
    reveal.shown = advance(reveal.shown, answer.content, now - frameAt);
    frameAt = now;
    if (reveal.shown < answer.content.length) {
      frame = requestAnimationFrame(revealMore);
    }
  }

  /** Shows all the text arrived, at once. */
  function stopRevealing() {
    cancelAnimationFrame(frame);
    frame = 0;
    reveal = null;
  }

  function suggest(text: string) {
    draft = text;
    composer?.focus();
  }
</script>

{#snippet copyButton(message: Message, title: string, extra: string)}
  <button
    type="button"
    class="text-muted-foreground hover:bg-muted hover:text-foreground inline-flex items-center gap-1 rounded-md px-2 py-1 text-xs {extra}"
    {title}
    onclick={() => copyMessage(message)}
  >
    {#if copied === message.id}<CheckIcon class="size-3.5" /> Copied{:else}<CopyIcon class="size-3.5" /> Copy{/if}
  </button>
{/snippet}

{#snippet messageBox()}
  {#if error}
    <Alert.Root variant="destructive" class="mb-3">
      <Alert.Description>
        {error.text}
        {#if error.provider}
          <Button variant="link" class="h-auto p-0" onclick={onOpenProvider}>Set up the AI provider</Button>
        {/if}
      </Alert.Description>
    </Alert.Root>
  {/if}
  <Composer
    bind:this={composer}
    conversation={session.id}
    bind:value={draft}
    bind:images
    {explanations}
    onExplanations={changeExplanations}
    {access}
    onAccess={changeAccess}
    {approval}
    onApproval={changeApproval}
    always={session.always_approved ?? []}
    onRevokeAlways={(risk) => void revoke(risk)}
    {running}
    onSend={send}
    onStop={stop}
    history={sent}
    suggestion={suggested}
  />
{/snippet}

<div class="flex min-h-0 flex-1">
  <div class="flex min-w-0 flex-1 flex-col">
    <Differences
      {differences}
      sessionId={session.id}
      onOperated={receiveAction}
      read={(read, otherwise) => differencesRead.read(read, otherwise)}
    />
    {#if empty}
      <Welcome onSuggest={suggest}>{@render messageBox()}</Welcome>
    {:else}
      {#if lastSent && lastAbove}
        <button
          type="button"
          class="bg-muted/40 hover:bg-muted/70 flex h-10 w-full shrink-0 items-center gap-3 border-y px-5 text-left text-sm"
          title="Go to your last message"
          onclick={() => goTo(lastSent.id)}
          transition:slide={{ duration: 150 }}
        >
          <span class="text-primary shrink-0 text-xs font-semibold tracking-wide uppercase">Your last message</span>
          <span class="min-w-0 truncate">{lastSent.text}</span>
          <span class="text-muted-foreground ml-auto flex shrink-0 items-center gap-1 text-xs">
            <ArrowUpIcon class="size-3.5" /> Go to it
          </span>
        </button>
      {/if}
      <div class="relative flex min-h-0 flex-1 flex-col">
      <div class="min-h-0 flex-1 overflow-y-auto" bind:this={scroller} onscroll={scrolled}>
        <div class="mx-auto flex max-w-conversation flex-col gap-8 px-5 pt-4 pb-10 md:pr-9" bind:this={content}>
          {#each messages as message (message.id)}
            {#if message.id === firstUnsummarised}
              <div class="text-muted-foreground flex items-center gap-3 text-xs" role="separator">
                <span class="bg-border h-px flex-1"></span>
                Earlier messages summarised for the model
                <span class="bg-border h-px flex-1"></span>
              </div>
            {/if}
            {#if message.role === 'user'}
              {@const written = splitImages(message.content)}
              <div class="group ml-auto flex max-w-[78%] flex-col items-end gap-1" data-sent={message.id}>
                {#if written.images.length > 0}
                  <MessageImages images={written.images} />
                {/if}
                {#if written.text !== ''}
                  <div class="bg-bubble rounded-3xl px-5 py-2.5 whitespace-pre-wrap [overflow-wrap:anywhere]">
                    {written.text}
                  </div>
                {/if}
                {@render copyButton(message, 'Copies your message', 'opacity-0 group-hover:opacity-100 focus-visible:opacity-100')}
              </div>
            {:else}
              <div class="flex max-w-full flex-col gap-3">
                {#each segments(shown(message)) as segment, index (index)}
                  {#if segment.kind === 'text'}
                    <Markdown text={segment.text} explanationsOpen={!closedExplanations[message.id]} />
                  {:else}
                    {#each segment.actions as action (action.id)}
                      {#if action.plan}
                        <PlanCard
                          {action}
                          steps={stepStates(action, actions)}
                          canDecide={usable() && running && message.status === 'streaming'}
                          onDecide={(decision) => decide(action, decision)}
                        />
                      {:else}
                        <ActionCard
                          {action}
                          {approval}
                          {access}
                          canDecide={usable() && running && message.status === 'streaming'}
                          onDecide={(decision, switchTo, always) => decide(action, decision, switchTo, always)}
                          onStop={() => stopOne(action)}
                        />
                      {/if}
                    {/each}
                  {/if}
                {/each}
                {#if thinking(message)}
                  <Waiting />
                {/if}
                {#if message.status !== 'streaming' && message.content}
                  <div class="text-muted-foreground -mt-1 flex items-center gap-1 text-xs">
                    {@render copyButton(message, 'Copies the whole answer, in Markdown', '')}
                    {#if explained(message)}
                      <button
                        type="button"
                        class="hover:bg-muted hover:text-foreground rounded-md px-2 py-1"
                        onclick={() => (closedExplanations[message.id] = !closedExplanations[message.id])}
                      >
                        {closedExplanations[message.id] ? 'Open explanations' : 'Close explanations'}
                      </button>
                    {/if}
                  </div>
                {/if}
                {#if statusLabels[message.status]}
                  <div class="mt-2 flex items-start gap-2 text-sm">
                    <Badge
                      class="shrink-0"
                      variant={message.status === 'interrupted' ? 'secondary' : 'destructive'}
                    >
                      {statusLabels[message.status]}
                    </Badge>
                    {#if endings[message.id] ?? message.ending}
                      <span class="text-muted-foreground min-w-0 [overflow-wrap:anywhere]"
                        >{endings[message.id] ?? message.ending}</span
                      >
                    {/if}
                  </div>
                {/if}
              </div>
            {/if}
          {/each}
          {#each queued as message (message.id)}
            {@const written = splitImages(message.content)}
            <div class="ml-auto flex max-w-[78%] flex-col items-end gap-1">
              <div class="flex flex-col items-end gap-1 opacity-60">
                {#if written.images.length > 0}
                  <MessageImages images={written.images} />
                {/if}
                {#if written.text !== ''}
                  <div class="bg-bubble rounded-3xl px-5 py-2.5 whitespace-pre-wrap [overflow-wrap:anywhere]">
                    {written.text}
                  </div>
                {/if}
              </div>
              <div class="text-muted-foreground flex items-center gap-1 text-xs">
                Waiting: Kelpy reads it at its next step
                <button
                  type="button"
                  class="hover:bg-muted hover:text-foreground rounded-md px-2 py-1"
                  title="Puts the message back in the message box to change it: it is not sent until you send it again"
                  onclick={() => takeBack(message)}
                >
                  Edit
                </button>
              </div>
            </div>
          {/each}
        </div>
      </div>
      {#if scrolls && marks.length > 1}
        {@const shown = yours.find((message) => message.id === pointed)}
        {@const at = marks.find((mark) => mark.id === pointed)?.at ?? 0}
        <nav class="pointer-events-none absolute top-3 right-3 bottom-3 hidden w-4 md:block" aria-label="Your messages">
          {#each marks as mark (mark.id)}
            {@const number = yours.find((message) => message.id === mark.id)?.number}
            <button
              type="button"
              class="group/mark pointer-events-auto absolute right-0 flex h-2.5 w-4 -translate-y-1/2 items-center justify-end"
              style:top="{mark.at * 100}%"
              aria-label="Go to your message {number}"
              onclick={() => goTo(mark.id)}
              onmouseenter={() => (pointed = mark.id)}
              onmouseleave={() => (pointed = null)}
              onfocus={() => (pointed = mark.id)}
              onblur={() => (pointed = null)}
            >
              <span
                class="group-hover/mark:bg-foreground h-[3px] rounded-full {mark.id === here
                  ? 'bg-primary w-4'
                  : 'bg-muted-foreground/40 w-3'}"
              ></span>
            </button>
          {/each}
          {#if shown}
            <div
              class="bg-popover text-popover-foreground pointer-events-none absolute right-6 w-72 -translate-y-1/2 rounded-lg border px-3 py-2 text-sm shadow-lg"
              style:top="{Math.min(Math.max(at, 0.1), 0.9) * 100}%"
            >
              <small class="text-muted-foreground block text-xs">Your message {shown.number}</small>
              <span class="line-clamp-4 whitespace-pre-wrap [overflow-wrap:anywhere]">{shown.text}</span>
            </div>
          {/if}
        </nav>
      {/if}
      {#if !following}
        <Button
          variant={waitingApproval ? 'default' : 'outline'}
          size="sm"
          class="absolute bottom-3 left-1/2 -translate-x-1/2 rounded-full shadow-md"
          onclick={() => scrollToEnd(true)}
          aria-label="Go to the end of the conversation"
          title="Go to the end of the conversation"
        >
          <ArrowDownIcon class="size-4" />
          {#if waitingApproval}Kelpy is waiting for your approval{:else if running}Kelpy is writing{/if}
        </Button>
      {/if}
      </div>
      <div class="mx-auto w-full max-w-conversation px-4 pb-3">
        <LoreBand answering={running} waiting={waitingApproval} />
        {@render messageBox()}
        <p class="text-muted-foreground mt-2 text-center text-xs">Press Enter to send, Shift+Enter for a new line.</p>
      </div>
    {/if}
  </div>
  {#if log}
    <CommandLog
      {actions}
      sessionId={session.id}
      title={session.title}
      onOperated={receiveAction}
      onClose={onCloseLog}
    />
  {/if}
</div>
