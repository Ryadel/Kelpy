<script lang="ts">
  import { untrack } from 'svelte';
  import * as Alert from '$lib/components/ui/alert';
  import ActionCard from './ActionCard.svelte';
  import { Button } from '$lib/components/ui/button';
  import * as Dialog from '$lib/components/ui/dialog';
  import { Switch } from '$lib/components/ui/switch';
  import {
    decideAction,
    decideConnection,
    describe,
    disconnectMinionClient,
    fetchConnections,
    fetchConversation,
    fetchMinion,
    saveMinionModes,
    setMinion,
    setMinionClientTrust,
    setMinionConfirm,
    setMinionTrustNew,
    setModes,
    stopAction,
    type Access,
    type Action,
    type Approval,
    type MinionView,
    type RemoteConnection,
    type Session,
  } from './api';
  import MinionConnect from './MinionConnect.svelte';
  import MinionModes from './MinionModes.svelte';
  import ThemeToggle from './ThemeToggle.svelte';

  /**
   * Minion mode's console, in place of the chat while it is on: how clients connect, what new clients start with,
   * the clients with their own modes, and what they do, live. Minion mode uses no AI model: nothing here asks one.
   */
  interface Props {
    minion: MinionView;
    /** Every conversation, kept current by the page: the clients' are those with `minion`, however renamed. */
    sessions: Session[];
    /** Count the changes Kelpy announced: connections, and the clients' calls. */
    connectionsChanges: number;
    activityChanges: number;
    onChanged: (minion: MinionView | null) => void;
    onSessionChanged: (session: Session) => void;
    /** Shows Kelpy's own conversations instead. */
    onConversations: () => void;
  }

  let { minion, sessions, connectionsChanges, activityChanges, onChanged, onSessionChanged, onConversations }: Props =
    $props();

  /** The latest calls shown in the activity; those waiting for approval show whatever their age. */
  const SHOWN = 60;

  let error = $state<string | null>(null);
  let busy = $state(false);
  let open = $state<RemoteConnection[]>([]);
  let asking = $state<RemoteConnection[]>([]);
  /** Every call of the clients, newest first, each with its client. */
  let calls = $state<{ client: string; action: Action }[]>([]);
  let now = $state(Date.now() / 1000);
  /** The calls whose details are shown, by action id. */
  let opened = $state<number[]>([]);

  function toggle(id: number) {
    opened = opened.includes(id) ? opened.filter((shown) => shown !== id) : [...opened, id];
  }

  const clientSessions = $derived(sessions.filter((session) => session.minion));
  const waiting = $derived(calls.filter((call) => call.action.state === 'waiting'));
  const latest = $derived(calls.slice(0, SHOWN));
  const host = $derived.by(() => {
    try {
      return new URL(minion.urls[0] ?? '').hostname;
    } catch {
      return 'this computer';
    }
  });
  const minutesLeft = $derived(
    minion.idle_close ? Math.max(0, Math.round((minion.since + minion.idle_close - now) / 60)) : null,
  );

  $effect(() => {
    const clock = setInterval(() => (now = Date.now() / 1000), 30_000);
    return () => clearInterval(clock);
  });

  $effect(() => {
    void connectionsChanges;
    untrack(() => void loadConnections());
  });

  // The calls are read at once, then again after a change, at most every half second.
  let reading: ReturnType<typeof setTimeout> | undefined;
  let read = false;
  $effect(() => {
    void activityChanges;
    void clientSessions.map((session) => session.id).join();
    untrack(() => {
      clearTimeout(reading);
      reading = setTimeout(() => void loadCalls(), read ? 500 : 0);
      read = true;
    });
    return () => clearTimeout(reading);
  });

  /**
   * Which reading of the connections, and of the calls, is the latest: a reading answered after a later one is
   * dropped, so that an approval decided meanwhile never shows as waiting again.
   */
  let connectionsRead = 0;
  let callsRead = 0;

  async function loadConnections() {
    const reading = ++connectionsRead;
    try {
      const read = await fetchConnections();
      if (reading !== connectionsRead) return;
      open = read.open.filter((connection) => connection.kind === 'minion');
      asking = read.waiting.filter((connection) => connection.kind === 'minion');
    } catch {
      // Read again at the next change.
    }
  }

  async function loadCalls() {
    const reading = ++callsRead;
    const read = await Promise.all(
      clientSessions.map(async (session) => {
        try {
          const conversation = await fetchConversation(session.id);
          const client = session.minion ?? '';
          return conversation.messages.flatMap((message) => message.actions.map((action) => ({ client, action })));
        } catch {
          return [];
        }
      }),
    );
    if (reading !== callsRead) return;
    calls = read.flat().sort((a, b) => b.action.created_at - a.action.created_at || b.action.id - a.action.id);
  }

  /** A client's conversation, made at its first call: by its id, however it is renamed. */
  function sessionOf(connection: RemoteConnection): Session | undefined {
    return clientSessions.find((session) => session.id === connection.session_id);
  }

  function callsOf(session: Session | undefined) {
    return session ? calls.filter((call) => call.action.session_id === session.id) : [];
  }

  /** The client's name without its address, as the activity shows it. */
  function shortName(client: string): string {
    return client.replace(/ at [^ ]+$/, '');
  }

  async function act(what: () => Promise<unknown>) {
    busy = true;
    error = null;
    try {
      await what();
    } catch (reason: unknown) {
      error = describe(reason);
    } finally {
      busy = false;
    }
  }

  const changeNew = (access: Access, approval: Approval) =>
    act(async () => {
      await saveMinionModes({ access, approval });
      onChanged({ ...minion, access, approval });
    });

  const changeConfirm = (confirm: boolean) =>
    act(async () => {
      await setMinionConfirm(confirm);
      onChanged(await fetchMinion());
    });

  const changeClient = (session: Session, access: Access, approval: Approval) =>
    act(async () => onSessionChanged(await setModes(session.id, { access, approval })));

  /** A decision from the card, as in the chat: refused, the card shows why. */
  async function decide(action: Action, decision: 'approve' | 'deny', switchTo?: Approval, always = false) {
    await decideAction(action.session_id, action.id, decision, switchTo, always);
    await loadCalls();
  }

  async function stop(action: Action) {
    await stopAction(action.session_id, action.id);
  }

  function sessionById(id: number): Session | undefined {
    return clientSessions.find((session) => session.id === id);
  }

  const admit = (connection: RemoteConnection, allow: boolean) =>
    act(async () => {
      await decideConnection(connection.id, allow);
      await loadConnections();
    });

  const disconnect = (connection: RemoteConnection) =>
    act(async () => {
      await disconnectMinionClient(connection.id);
      await loadConnections();
    });

  /** Where the administrator chose, in this browser, not to be warned again before giving Full trust. */
  const TRUST_WARNING = 'kelpy.minion.fullTrustWarning';
  /** The warning shown before giving Full trust: to whom, and what follows once accepted. */
  let warning = $state<{ who: string; go: () => void } | null>(null);
  let noMore = $state(false);

  /** Runs `go` once the administrator read what Full trust does, unless they chose not to be warned again. */
  function warnFirst(who: string, go: () => void) {
    if (localStorage.getItem(TRUST_WARNING) === 'off') {
      go();
      return;
    }
    noMore = false;
    warning = { who, go };
  }

  function accept() {
    if (noMore) localStorage.setItem(TRUST_WARNING, 'off');
    const go = warning?.go;
    warning = null;
    go?.();
  }

  /** Full trust, turned on once the administrator read what it does; turned off at once. */
  function trust(connection: RemoteConnection, on: boolean) {
    const run = () =>
      void act(async () => {
        await setMinionClientTrust(connection.id, on);
        await loadConnections();
      });
    if (on) warnFirst(connection.user, run);
    else run();
  }

  /** Full trust for every new client, from now on and at the next start; the clients connected keep theirs. */
  function trustNew(on: boolean) {
    const run = () =>
      void act(async () => {
        await setMinionTrustNew(on);
        onChanged(await fetchMinion());
      });
    if (on) warnFirst('every new client', run);
    else run();
  }

  const turnOff = () => act(async () => onChanged(await setMinion(false)));

  function time(seconds: number): string {
    return new Date(seconds * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
  }

  /** The date of a call, above its time in the activity: Minion mode can stay on for days. */
  function day(seconds: number): string {
    return new Date(seconds * 1000).toLocaleDateString([], { day: '2-digit', month: '2-digit', year: 'numeric' });
  }

  /**
   * What a call does, in one line: the command a client wrote, or what Kelpy's own tool changes or reads (the
   * scripts behind its inspections say little).
   */
  function what(action: Action): string {
    return action.tool === 'run_command' && action.command ? action.command.split('\n')[0] : action.summary;
  }

  function outcome(action: Action): { text: string; tone: 'ok' | 'no' | 'wait' | 'run' } {
    switch (action.state) {
      case 'done':
        return {
          text:
            action.exit_code && action.exit_code !== 0
              ? `✗ exit ${action.exit_code}`
              : `✓${(action.duration_ms ?? 0) >= 100 ? ` ${((action.duration_ms ?? 0) / 1000).toFixed(1)} s` : ''}`,
          tone: action.exit_code && action.exit_code !== 0 ? 'no' : 'ok',
        };
      case 'waiting':
        return { text: '◌ waits for approval', tone: 'wait' };
      case 'running':
        return { text: action.phase ?? 'running…', tone: 'run' };
      case 'denied':
        return { text: '✗ denied', tone: 'no' };
      case 'failed':
        return { text: '✗ failed', tone: 'no' };
      default:
        return { text: '? not known', tone: 'wait' };
    }
  }
</script>

<div class="minion-console flex h-dvh flex-col">
  <header class="minion-top flex shrink-0 flex-wrap items-center gap-x-4 gap-y-1 px-4 py-2.5">
    <span class="flex shrink-0 items-center gap-2 text-[17px] font-semibold tracking-tight">
      <!-- The mark as in the conversations' sidebar; on the dark theme the same glow lifts it from the bar. -->
      <span class="relative inline-grid size-7 shrink-0 place-items-center">
        <span class="mark-glow -inset-3" aria-hidden="true"></span>
        <img src="/brand/kelpy-light.svg" alt="" width="28" height="28" class="relative size-7 object-contain" />
      </span>
      <!-- The pill's text on Kelpy's baseline. -->
      <span class="flex items-baseline gap-4">
        Kelpy
        <span class="minion-pill">MINION</span>
      </span>
    </span>
    <span class="min-w-0 truncate text-sm">Clients you allow can work on {host} using Kelpy</span>
    <span class="ml-auto text-xs opacity-80">
      since {time(minion.since).slice(0, 5)}{minutesLeft !== null
        ? ` · closes after ${Math.round((minion.idle_close ?? 0) / 60)} min without calls (${minutesLeft} min left)`
        : ''}
    </span>
    <span class="[&_button]:!text-current"><ThemeToggle /></span>
    <Button variant="outline" size="sm" class="minion-off" disabled={busy} onclick={turnOff}>Turn off</Button>
  </header>
  <p class="minion-note shrink-0 px-4 py-2 text-sm">
    Minion mode <b>uses no AI model and consumes no tokens</b>: each client's own model decides what to do, and every
    call goes through this computer's access and approvals, its Command log and its records.
  </p>

  <!--
    Wide, the page does not scroll: each column scrolls by itself if it must, and the Activity fills what is left of
    the right one with a scrollbar of its own. Narrow, the page scrolls and the Activity keeps a fixed height.
  -->
  <div class="min-h-0 flex-1 overflow-y-auto lg:flex lg:flex-col lg:overflow-hidden">
    {#if error}
      <div class="shrink-0 px-4 pt-4">
        <Alert.Root variant="destructive"><Alert.Description>{error}</Alert.Description></Alert.Root>
      </div>
    {/if}
    <div class="grid gap-4 p-4 lg:min-h-0 lg:flex-1 lg:grid-cols-[24rem_1fr] lg:grid-rows-[minmax(0,1fr)]">
      <div class="grid content-start gap-4 lg:min-h-0 lg:overflow-y-auto">
        <section class="minion-card">
          <h2 class="minion-heading">Connect</h2>
          <MinionConnect {minion} {onChanged} onError={(failure) => (error = failure)} />
        </section>
        <section class="minion-card">
          <h2 class="minion-heading">New clients start with</h2>
          <MinionModes
            label="New clients"
            access={minion.access ?? 'read_only'}
            approval={minion.approval ?? 'ask'}
            disabled={busy}
            onChange={changeNew}
          />
          <p class="minion-hint mt-2.5">
            Restrictive by default. At start: <code>--minion-access</code>, <code>--minion-approval</code>.
          </p>
          <label class="minion-hint mt-2.5 flex items-center gap-2">
            <Switch
              checked={minion.confirm}
              disabled={busy}
              aria-label="Confirm each new client, whatever its access"
              onCheckedChange={changeConfirm}
            />
            Confirm each new client, whatever its access
          </label>
          <label class="minion-hint mt-2.5 flex items-center gap-2">
            <Switch
              checked={minion.trust_new ?? false}
              disabled={busy}
              aria-label="Full trust for every new client"
              onCheckedChange={trustNew}
            />
            Full trust for every new client
          </label>
          {#if minion.trust_new}
            <p class="minion-hint mt-1 text-amber-600 dark:text-amber-400">
              Each client that comes in gets Full trust: its calls run without asking, the floor included. Take it back on
              its row.
            </p>
          {/if}
          <p class="minion-hint mt-1">
            Asked about once, as a new SSH host; an access can ask on its own too. At start:
            <code>--minion-confirm-clients</code>.
            {#if minion.allowed.length > 0}
              Clients from {minion.allowed.join(', ')} are let in without asking, with an access's token.
            {/if}
          </p>
        </section>
      </div>

      <div class="flex min-w-0 flex-col gap-4 lg:min-h-0 lg:overflow-y-auto">
        {#each waiting as call (call.action.id)}
          {@const session = sessionById(call.action.session_id)}
          <section class="minion-ask grid shrink-0 gap-2" aria-live="polite">
            <p class="text-xs text-amber-800 dark:text-amber-200">
              Asked on the client too, when it can ask its user: the first answer counts.
            </p>
            <ActionCard
              action={call.action}
              approval={session?.approval ?? 'ask'}
              access={session?.access ?? 'read_only'}
              author={shortName(call.client)}
              offersPlan={false}
              canDecide={!busy}
              onDecide={(decision, switchTo, always) => decide(call.action, decision, switchTo, always)}
              onStop={() => stop(call.action)}
            />
          </section>
        {/each}

        <section class="minion-card shrink-0">
          <h2 class="minion-heading">
            Clients
            <span class="minion-hint font-normal">{open.length} connected{asking.length > 0 ? ` · ${asking.length} asking` : ''}</span>
          </h2>
          {#if open.length === 0 && asking.length === 0}
            <p class="minion-hint">None yet: a client connects with the address and an access's token.</p>
          {/if}
          <div class="grid gap-1">
            {#each asking as connection (connection.id)}
              <div class="minion-row minion-asking">
                <div class="min-w-0">
                  <p class="truncate font-medium"><i class="minion-dot bg-amber-500"></i>{connection.user}</p>
                  <p class="minion-hint">{connection.address} · asks to connect</p>
                </div>
                <p class="text-xs text-amber-800 dark:text-amber-200">
                  Would start with {minion.access === 'full' ? 'Full' : 'Read-only'} · {minion.approval === 'auto' ? 'Auto' : 'Ask'}.
                  Allow it only if you started it.
                </p>
                <span class="flex gap-2">
                  <Button size="sm" class="bg-amber-500 text-black hover:bg-amber-400" disabled={busy} onclick={() => admit(connection, true)}>
                    Allow
                  </Button>
                  <Button size="sm" variant="outline" disabled={busy} onclick={() => admit(connection, false)}>Refuse</Button>
                </span>
              </div>
            {/each}
            {#each open as connection (connection.id)}
              {@const session = sessionOf(connection)}
              {@const made = callsOf(session)}
              <div class={connection.trusted ? 'minion-row minion-trusted' : 'minion-row'}>
                <div class="min-w-0">
                  <p class="truncate font-medium">
                    <i class="minion-dot bg-emerald-500"></i>{connection.user}
                    {#if connection.trusted}<span class="minion-full-trust">FULL TRUST</span>{/if}
                    {#if connection.by_hand}<span
                        class="minion-by-hand"
                        title="It called at least once with curl or a script rather than through its MCP client"
                        >BY HAND</span
                      >{/if}
                  </p>
                  <p class="minion-hint">
                    {connection.address} · since {day(connection.since)} {time(connection.since).slice(0, 5)}{connection.allowed_by
                      ? ` · ${connection.allowed_by}`
                      : ''}
                  </p>
                  {#if (connection.programs?.length ?? 0) > 1}
                    <p class="minion-hint text-amber-600 dark:text-amber-400">
                      Several programs share this access from this address ({connection.programs?.join(', ')}): they are one
                      client, with one conversation. To keep them apart, give each an access of its own.
                    </p>
                  {/if}
                  <label class="minion-hint mt-1 flex items-center gap-2" title="Its calls run without asking, the floor included">
                    <Switch
                      checked={connection.trusted ?? false}
                      disabled={busy}
                      aria-label={`Full trust for ${connection.user}`}
                      onCheckedChange={(on) => trust(connection, on)}
                    />
                    Full trust
                  </label>
                </div>
                {#if session}
                  <MinionModes
                    label={connection.user}
                    access={session.access}
                    approval={session.approval}
                    disabled={busy}
                    onChange={(access, approval) => changeClient(session, access, approval)}
                  />
                {:else}
                  <p class="minion-hint" title="Its conversation is made at its first call">
                    Starts with {minion.access === 'full' ? 'Full' : 'Read-only'} · {minion.approval === 'auto' ? 'Auto' : 'Ask'} at its
                    first call
                  </p>
                {/if}
                <p class="minion-hint whitespace-nowrap">
                  {made.length} {made.length === 1 ? 'call' : 'calls'}{made[0] ? ` · last ${time(made[0].action.created_at).slice(0, 5)}` : ''}
                </p>
                <Button
                  variant="outline"
                  size="sm"
                  disabled={busy}
                  title="Its call under way stops, and it cannot connect again until Minion mode starts again or you renew its access's token"
                  onclick={() => disconnect(connection)}
                >
                  Disconnect
                </Button>
              </div>
            {/each}
          </div>
        </section>

        <!-- At least 16rem tall: with many calls waiting above, the column scrolls instead of squeezing it. -->
        <section class="minion-card flex flex-col lg:min-h-64 lg:flex-1">
          <h2 class="minion-heading shrink-0">
            Activity <span class="minion-hint font-normal">every call, live; Details shows what the client asked and what came of it</span>
          </h2>
          {#if calls.length === 0}
            <p class="minion-hint">No calls yet.</p>
          {/if}
          <ol class="minion-calls grid max-h-[60dvh] min-h-0 content-start overflow-y-auto lg:max-h-none lg:flex-1">
            {#each latest as call (call.action.id)}
              {@const result = outcome(call.action)}
              <li class="minion-call">
                <span class="minion-time">{day(call.action.created_at)}</span>
                <span class="minion-client truncate" title={call.client}>{shortName(call.client)}</span>
                <span class="minion-tool">{call.action.tool}</span>
                <span class="minion-what truncate" title={what(call.action)}>{what(call.action)}</span>
                <span class={`minion-result minion-${result.tone}`} title={call.action.always === 'trusted' ? 'Ran under Full trust' : undefined}
                  >{result.text}{call.action.always === 'trusted' ? ' ⚑' : ''}</span
                >
                <button
                  type="button"
                  class="minion-toggle"
                  aria-expanded={opened.includes(call.action.id)}
                  onclick={() => toggle(call.action.id)}
                >
                  {opened.includes(call.action.id) ? 'Hide' : 'Details'}
                </button>
                <!-- The time under the date, the reason beside it, as in the terminal's console. -->
                <span class="minion-time">{time(call.action.created_at)}</span>
                {#if call.action.reason}<span class="minion-why minion-reason">{call.action.reason}</span>{/if}
                {#if opened.includes(call.action.id)}
                  {@const session = sessionById(call.action.session_id)}
                  <!-- The call as its conversation shows it: the full command or change, the reason, the output. -->
                  <div class="minion-details">
                    <ActionCard
                      action={call.action}
                      approval={session?.approval ?? 'ask'}
                      access={session?.access ?? 'read_only'}
                      author={shortName(call.client)}
                      offersPlan={false}
                      canDecide={!busy}
                      onDecide={(decision, switchTo, always) => decide(call.action, decision, switchTo, always)}
                      onStop={() => stop(call.action)}
                    />
                  </div>
                {/if}
              </li>
            {/each}
          </ol>
        </section>
      </div>
    </div>
  </div>
  <footer class="flex shrink-0 justify-end px-4 py-2.5 text-xs">
    <button type="button" class="text-muted-foreground hover:text-foreground underline-offset-4 hover:underline" onclick={onConversations}>
      Kelpy's own conversations
    </button>
  </footer>
</div>

<Dialog.Root
  open={warning !== null}
  onOpenChange={(open) => {
    if (!open) warning = null;
  }}
>
  <Dialog.Content class="sm:max-w-lg">
    <Dialog.Header>
      <Dialog.Title>Full trust for {warning?.who}?</Dialog.Title>
      <Dialog.Description>
        Every call runs without asking you, the actions that always ask included: SSH, the firewall, the network, boot
        files, reboots, removing packages, deleting files, files that may hold secrets. Risky commands are recognised by
        their text, which is no guarantee. Its conversation's System access and Approval mode stay as they are, and
        apply again as soon as you turn this off. It ends when the client disconnects or Minion mode stops.
      </Dialog.Description>
    </Dialog.Header>
    <label class="flex items-center gap-2 text-sm">
      <input type="checkbox" bind:checked={noMore} />
      Don't ask me again
    </label>
    <Dialog.Footer>
      <Button variant="outline" onclick={() => (warning = null)}>Cancel</Button>
      <Button onclick={accept}>Give Full trust</Button>
    </Dialog.Footer>
  </Dialog.Content>
</Dialog.Root>

<style>
  .minion-console {
    background: var(--minion-page);
  }

  .minion-top {
    background: var(--minion-bar);
    color: var(--minion-bar-text);
    border-bottom: 1px solid var(--minion-border);
  }

  .minion-top :global(.minion-off) {
    border-color: rgb(240 122 122 / 55%);
    background: transparent;
    color: inherit;
  }

  .minion-note {
    border-bottom: 1px solid var(--minion-border);
    background: var(--minion-soft);
    color: var(--minion-text);
  }

  .minion-note b {
    color: var(--color-foreground);
    font-weight: 500;
  }

  .minion-card {
    border: 1px solid var(--minion-border);
    border-radius: 0.75rem;
    background: var(--minion-card);
    padding: 0.875rem 1rem;
  }

  .minion-heading {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 0.75rem;
    margin-bottom: 0.75rem;
    font-size: 0.875rem;
    font-weight: 600;
  }

  .minion-row {
    display: grid;
    grid-template-columns: minmax(10rem, 1fr) auto auto auto;
    align-items: center;
    gap: 0.5rem 1rem;
    border-top: 1px solid var(--color-border);
    padding: 0.5rem 0.25rem;
    font-size: 0.875rem;
  }

  .minion-trusted {
    box-shadow: inset 3px 0 0 var(--color-amber-500, #f59e0b);
  }

  .minion-by-hand {
    margin-left: 0.5rem;
    border-radius: 0.25rem;
    border: 1px solid currentColor;
    padding: 0 0.35rem;
    font-size: 0.65rem;
    font-weight: 700;
    letter-spacing: 0.05em;
    vertical-align: middle;
    opacity: 0.75;
  }

  .minion-full-trust {
    margin-left: 0.5rem;
    border-radius: 0.25rem;
    background: var(--color-amber-500, #f59e0b);
    color: black;
    padding: 0 0.35rem;
    font-size: 0.65rem;
    font-weight: 700;
    letter-spacing: 0.05em;
    vertical-align: middle;
  }

  .minion-row:first-child {
    border-top: 0;
  }

  .minion-asking {
    border-radius: 0.5rem;
    background: rgb(240 178 62 / 7%);
  }

  .minion-dot {
    display: inline-block;
    width: 0.5rem;
    height: 0.5rem;
    margin-right: 0.45rem;
    border-radius: 9999px;
  }

  .minion-ask {
    border: 1px solid rgb(240 178 62 / 55%);
    border-radius: 0.75rem;
    background: rgb(240 178 62 / 8%);
    padding: 0.75rem 0.875rem;
    font-size: 0.875rem;
  }

  /* The Activity's own scrollbar: its room kept, so the rows do not shift when it appears. */
  .minion-calls {
    scrollbar-gutter: stable;
  }

  .minion-call {
    display: grid;
    grid-template-columns: 5.25rem 8rem 8rem minmax(0, 1fr) auto auto;
    align-items: baseline;
    gap: 0.25rem 0.75rem;
    border-top: 1px solid var(--color-border);
    padding: 0.45rem 0;
    font-size: 0.8125rem;
  }

  .minion-call:first-child {
    border-top: 0;
  }

  .minion-time {
    color: var(--color-muted-foreground);
    font-family: var(--font-mono, ui-monospace, monospace);
    font-size: 0.75rem;
  }

  .minion-client {
    color: var(--minion);
  }

  .minion-tool {
    color: var(--color-muted-foreground);
    font-family: var(--font-mono, ui-monospace, monospace);
    font-size: 0.75rem;
  }

  .minion-what {
    font-family: var(--font-mono, ui-monospace, monospace);
    font-size: 0.78rem;
  }

  .minion-result {
    white-space: nowrap;
    font-size: 0.78rem;
  }

  .minion-ok {
    color: rgb(16 150 90);
  }

  .minion-no {
    color: rgb(220 70 70);
  }

  .minion-wait {
    color: rgb(200 130 10);
  }

  .minion-run {
    color: var(--minion);
  }

  :global(.dark) .minion-ok {
    color: #7fd39b;
  }

  :global(.dark) .minion-no {
    color: #f07a7a;
  }

  :global(.dark) .minion-wait {
    color: #f0b23e;
  }

  .minion-why {
    color: var(--minion-text);
    font-size: 0.8rem;
    font-style: italic;
  }

  .minion-why::before {
    content: '↳ ';
    font-style: normal;
    color: var(--color-muted-foreground);
  }

  .minion-reason {
    grid-column: 2 / -1;
  }

  .minion-toggle {
    color: var(--minion);
    font-size: 0.75rem;
    white-space: nowrap;
    text-underline-offset: 3px;
  }

  .minion-toggle:hover {
    text-decoration: underline;
  }

  .minion-details {
    grid-column: 1 / -1;
    padding: 0.25rem 0 0.35rem;
  }

  @media (max-width: 720px) {
    .minion-row {
      grid-template-columns: 1fr;
    }

    .minion-call {
      grid-template-columns: 5.25rem minmax(0, 1fr) auto auto;
    }

    .minion-client,
    .minion-tool {
      display: none;
    }
  }
</style>
