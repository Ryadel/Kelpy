<script lang="ts">
  import { onMount, untrack } from 'svelte';
  import BookOpenIcon from '@lucide/svelte/icons/book-open';
  import SparklesIcon from '@lucide/svelte/icons/sparkles';
  import CheckIcon from '@lucide/svelte/icons/check';
  import ChevronDownIcon from '@lucide/svelte/icons/chevron-down';
  import CpuIcon from '@lucide/svelte/icons/cpu';
  import FolderIcon from '@lucide/svelte/icons/folder';
  import KeyRoundIcon from '@lucide/svelte/icons/key-round';
  import LogOutIcon from '@lucide/svelte/icons/log-out';
  import PanelLeftIcon from '@lucide/svelte/icons/panel-left';
  import PowerIcon from '@lucide/svelte/icons/power';
  import NetworkIcon from '@lucide/svelte/icons/network';
  import ShieldCheckIcon from '@lucide/svelte/icons/shield-check';
  import XIcon from '@lucide/svelte/icons/x';
  import BellRingIcon from '@lucide/svelte/icons/bell-ring';
  import SlidersHorizontalIcon from '@lucide/svelte/icons/sliders-horizontal';
  import SquarePenIcon from '@lucide/svelte/icons/square-pen';
  import SquareTerminalIcon from '@lucide/svelte/icons/square-terminal';
  import { Button } from '$lib/components/ui/button';
  import * as Dialog from '$lib/components/ui/dialog';
  import * as DropdownMenu from '$lib/components/ui/dropdown-menu';
  import * as Alert from '$lib/components/ui/alert';
  import { cn } from '$lib/utils';
  import {
    describe,
    fetchProvider,
    fetchSuggestions,
    fetchMinion,
    setMinion,
    finishChatGptSignIn,
    keepChatGptReturn,
    takeChatGptReturn,
    fetchSessions,
    fetchStatus,
    signIn,
    signOut,
    takeCodeFromLink,
    Unauthorized,
    Unreachable,
    type ChatGptCallback,
    type MinionView,
    type ProviderInfo,
    type RuntimeEvent,
    type RuntimeStatus,
    type Session,
    saveSuggestions,
  } from './lib/api';
  import Chat from './lib/Chat.svelte';
  import ConnectionDialog from './lib/ConnectionDialog.svelte';
  import MinionDialog from './lib/MinionDialog.svelte';
  import MinionConsole from './lib/MinionConsole.svelte';
  import FilesDialog from './lib/FilesDialog.svelte';
  import NewConversation from './lib/NewConversation.svelte';
  import type { Outgoing } from './lib/Composer.svelte';
  import ProviderDialog from './lib/ProviderDialog.svelte';
  import CopilotSummary from './lib/CopilotSummary.svelte';
  import ResizeHandle from './lib/ResizeHandle.svelte';
  import RestartDialog from './lib/RestartDialog.svelte';
  import SecretsDialog from './lib/SecretsDialog.svelte';
  import Sessions from './lib/Sessions.svelte';
  import SignIn from './lib/SignIn.svelte';
  import StopDialog from './lib/StopDialog.svelte';
  import ThemeToggle from './lib/ThemeToggle.svelte';
  import { connection, usable, watchConnection } from './lib/connection.svelte';
  import { kept, merged } from './lib/conversations';
  import { appendDraft } from './lib/drafts';
  import { splitImages } from './lib/images';
  import { lore, showLore } from './lib/lore.svelte';
  import { elevation, justRestarted, refreshElevation } from './lib/elevation.svelte';
  import { runtime } from './lib/runtime.svelte';
  import { SIDEBAR, loadWidth, saveWidth } from './lib/panels';
  import { watchEvents } from './lib/events';

  type View =
    | { kind: 'connecting' }
    | { kind: 'sign-in'; notice: string | null }
    | { kind: 'ready' }
    | { kind: 'stopped' }
    | { kind: 'error'; message: string };

  let view = $state<View>({ kind: 'connecting' });
  const status = $derived(runtime.status);
  let provider = $state<ProviderInfo | null>(null);
  let sessions = $state<Session[]>([]);
  /** The open conversation; none means a new one, created with its first message. */
  let selected = $state<number | null>(null);
  /**
   * Whether the list of conversations has been read. The page opens without it: Kelpy reads it from its store,
   * which can be slow while it saves, and status and provider are enough to show the page.
   */
  let listed = $state(false);
  /** The user chose what to open before the list arrived: the list does not change it. */
  let picked = $state(false);
  /** The first message of a conversation just created, for its `Chat` to send. */
  let start = $state<{ id: number; message: Outgoing } | null>(null);
  let providerOpen = $state(false);
  /** The outcome of a return from OpenAI's sign-in page, shown by the provider dialog. */
  let afterChatGpt = $state<{ error: string | null } | null>(null);
  let stopOpen = $state(false);
  /** Shown once after the page reloaded onto the Kelpy restarted as administrator. */
  let restartedNotice = $state(false);
  /** The conversations with an action waiting for approval. */
  let waiting = $state<number[]>([]);
  /**
   * How many times Kelpy told which conversations wait: a list of conversations asked before the last time is older
   * than what it told, and does not replace it.
   */
  let waitingTold = 0;
  /** The waiting ones the notice was closed for: it shows again when another starts waiting. */
  let waitingDismissed = $state<number[]>([]);
  /** The conversations waiting, other than the one open, that the notice points to. */
  const waitingElsewhere = $derived(
    waiting.filter((id) => id !== selected && !waitingDismissed.includes(id) && sessions.some((session) => session.id === id)),
  );
  let secretsOpen = $state(false);
  let filesOpen = $state(false);
  /** Count the changes Kelpy announced, for the open dialog to read them again. */
  let secretsChanges = $state(0);
  let filesChanges = $state(0);
  let connectionsChanges = $state(0);
  /** Minion mode, when on, and whether the dialog that turns it on is open. */
  let minion = $state<MinionView | null>(null);
  let minionOpen = $state(false);
  /**
   * While Minion mode is on, its console takes the page; Kelpy's own conversations stay one link away. Each time
   * it turns on, the console shows again.
   */
  let consoleShown = $state(true);
  let minionStarting = $state(false);

  /**
   * Turns Minion mode on at once, as it was set last time, its console in place of the conversations; when it
   * cannot start so, the dialog that sets it up opens.
   */
  async function startMinion() {
    minionStarting = true;
    try {
      minion = await setMinion(true);
      consoleShown = true;
    } catch {
      minionOpen = true;
    } finally {
      minionStarting = false;
    }
  }
  const showConsole = $derived(minion !== null && consoleShown);
  let minionSince: number | null = null;
  $effect(() => {
    const since = minion?.since ?? null;
    if (since !== null && since !== untrack(() => minionSince)) consoleShown = true;
    minionSince = since;
  });
  /** Counts the changes of answers and actions Kelpy announced: the console reads the clients' calls again. */
  let activityChanges = $state(0);
  /** On wide screens the conversations are a sidebar, which can be hidden. */
  let sidebarOpen = $state(true);
  /** Its width, dragged by its edge and kept in this browser. */
  let sidebarWidth = $state(loadWidth(SIDEBAR));
  $effect(() => saveWidth(SIDEBAR, sidebarWidth));
  /** On small screens the conversations open in a panel instead. */
  let sessionsOpen = $state(false);
  /** The Command log panel, beside the open conversation: it stays open, or closed, across reloads. */
  const LOG_KEY = 'kelpy.command-log';
  let logOpen = $state(localStorage.getItem(LOG_KEY) === 'open');
  $effect(() => localStorage.setItem(LOG_KEY, logOpen ? 'open' : 'closed'));
  let chat = $state<Chat | null>(null);
  /** Whether Kelpy suggests the next message after each answer: one setting for every conversation and interface. */
  let suggestions = $state(false);
  /** Ends the subscription to Kelpy's events, which keeps the page in step with every other page and interface. */
  let stopEvents: (() => void) | null = null;
  let loadRetry: ReturnType<typeof setTimeout> | undefined;

  const current = $derived(sessions.find((session) => session.id === selected) ?? null);

  /** The name of the configured service, such as `Groq`. */
  const serviceName = $derived.by(() => {
    const configured = provider?.configured;
    const name = provider?.services.find((service) => service.id === configured?.service)?.name;
    return configured ? (name ?? configured.kind) : null;
  });

  const needed = $derived(
    provider?.needs === 'sign_in' ? 'Not signed in' : provider?.needs === 'key' ? 'No API key' : null,
  );

  /**
   * A request failed. Without a session, a page opened by the user asks for the code; a page already in use keeps
   * what it shows and only says that its session ended (see `connection.expired`). When Kelpy cannot be reached, the
   * page stays as it is, marked as disconnected, and catches up once Kelpy answers again.
   */
  function fail(reason: unknown, notice: string | null = null) {
    if (reason instanceof Unauthorized) {
      if (view.kind === 'ready') {
        connection.expired = true;
      } else {
        view = { kind: 'sign-in', notice };
      }
    } else if (!(reason instanceof Unreachable)) {
      view = { kind: 'error', message: describe(reason) };
    }
  }

  // Signed out, stopped or failed: nothing more to follow.
  $effect(() => {
    if (view.kind !== 'ready' && view.kind !== 'connecting') {
      untrack(endEvents);
    }
  });

  function endEvents() {
    clearTimeout(loadRetry);
    stopEvents?.();
    stopEvents = null;
  }

  async function catchUp() {
    try {
      let fetched: Session[];
      const told = waitingTold;
      [runtime.status, provider, fetched] = await Promise.all([fetchStatus(), fetchProvider(), fetchSessions()]);
      void refreshSuggestions();
      void refreshMinion();
      listedNow(fetched, told);
      void refreshElevation();
      connection.resumed += 1;
    } catch (reason: unknown) {
      fail(reason);
    }
  }

  async function load(notice: string | null = null) {
    endEvents();
    view = { kind: 'connecting' };
    const events = watchEvents({
      onEvent: receive,
      onResumed: () => { if (view.kind === 'ready') void catchUp(); },
      onEnded: fail,
    });
    stopEvents = events.stop;
    try {
      await events.subscribed;
      // Asked now, after the subscription, so that no change is missed; awaited only by the list.
      const told = waitingTold;
      const listing = fetchSessions();
      listing.catch(() => {});
      const [loadedStatus, loadedProvider] = await Promise.all([fetchStatus(), fetchProvider()]);
      if (stopEvents !== events.stop) return;
      runtime.status = loadedStatus;
      provider = loadedProvider;
      void refreshSuggestions();
      const minionRead = refreshMinion();
      view = { kind: 'ready' };
      void list(listing, events.stop, told);
      await refreshElevation();
      if (justRestarted() && elevation.view?.elevated) {
        restartedNotice = true;
        setTimeout(() => (restartedNotice = false), 10_000);
      }
      const callback = takeChatGptReturn();
      if (callback) {
        await finishChatGpt(callback);
      } else if (!provider.configured || provider.needs) {
        // First visit, or a sign-in or key lost when Kelpy stopped: ask for it before the first message, not after.
        // Not while Kelpy serves as a minion, which needs no AI.
        await minionRead;
        if (!minion) providerOpen = true;
      }
    } catch (reason: unknown) {
      if (stopEvents !== events.stop) return;
      // One successful parallel request can mark the connection reachable even when another request failed.
      if (reason instanceof Unreachable && view.kind === 'connecting') {
        loadRetry = setTimeout(() => void load(notice), 2_000);
      } else {
        fail(reason, notice);
      }
    }
  }

  /**
   * Puts the conversations read in the list; the first time, opens the most recent unless the user chose meanwhile.
   * Which wait is taken from them only if Kelpy told nothing newer since they were asked for, when it had told `told`.
   */
  function listedNow(fetched: Session[], told: number) {
    sessions = merged(sessions, fetched);
    if (told === waitingTold) {
      waiting = fetched.filter((session) => session.waiting).map((session) => session.id);
    }
    if (!listed && !picked) selected ??= sessions[0]?.id ?? null;
    listed = true;
  }

  /** Waits for the list of conversations, asked again while Kelpy cannot be reached. */
  async function list(listing: Promise<Session[]>, watch: () => void, told: number) {
    try {
      const fetched = await listing;
      if (stopEvents !== watch) return;
      listedNow(fetched, told);
    } catch (reason: unknown) {
      if (stopEvents !== watch) return;
      if (reason instanceof Unreachable) {
        loadRetry = setTimeout(() => {
          const again = waitingTold;
          void list(fetchSessions(), watch, again);
        }, 2_000);
      } else {
        fail(reason);
      }
    }
  }

  /** Completes a sign-in with ChatGPT, back from OpenAI's page, and shows the outcome in the provider dialog. */
  async function finishChatGpt(callback: ChatGptCallback) {
    let error: string | null = null;
    try {
      await finishChatGptSignIn(callback);
    } catch (reason: unknown) {
      if (reason instanceof Unauthorized) {
        throw reason;
      }
      error = describe(reason);
    }
    afterChatGpt = { error };
    providerOpen = true;
  }

  $effect(() => {
    if (!providerOpen) {
      afterChatGpt = null;
    }
  });

  async function refreshProvider() {
    try {
      provider = await fetchProvider();
    } catch (reason: unknown) {
      fail(reason);
    }
  }

  async function refreshMinion() {
    try {
      minion = await fetchMinion();
    } catch (reason: unknown) {
      fail(reason);
    }
  }

  async function refreshSuggestions() {
    try {
      suggestions = (await fetchSuggestions()).enabled;
    } catch (reason: unknown) {
      fail(reason);
    }
  }

  async function changeSuggestions(enabled: boolean) {
    try {
      suggestions = (await saveSuggestions(enabled)).enabled;
      if (!suggestions) chat?.dropSuggestion();
    } catch (reason: unknown) {
      fail(reason);
    }
  }

  /** A change made here or anywhere else: by this page, another page, or another interface. */
  function receive(event: RuntimeEvent) {
    switch (event.type) {
      case 'session_created':
      case 'session_changed':
        keep(event.session);
        if (minion) activityChanges += 1;
        break;
      case 'session_deleted':
        forget(event.id);
        break;
      case 'answer_started':
      case 'answer_ended':
        chat?.receive(event);
        if (minion) activityChanges += 1;
        break;
      case 'queue_changed':
        // Given back in a conversation not open: kept with its text, for when it opens.
        if (!chat?.receiveQueue(event)) {
          for (const message of event.returned) {
            appendDraft(event.session_id, splitImages(message.content).text);
          }
        }
        break;
      case 'action_changed':
        chat?.receiveAction(event.action);
        if (minion) activityChanges += 1;
        break;
      case 'differences_changed':
        void chat?.refreshDifferences();
        break;
      case 'provider_changed':
        void refreshProvider();
        break;
      case 'suggestion':
        chat?.receiveSuggestion(event);
        break;
      case 'suggestions_changed':
        suggestions = event.enabled;
        if (!event.enabled) chat?.dropSuggestion();
        break;
      case 'secrets_changed':
        secretsChanges += 1;
        break;
      case 'files_changed':
        filesChanges += 1;
        break;
      case 'connections_changed':
        connectionsChanges += 1;
        break;
      case 'minion_changed':
        void refreshMinion();
        break;
      case 'approvals_waiting':
        if (minion) activityChanges += 1;
        waitingTold += 1;
        waiting = event.sessions;
        waitingDismissed = waitingDismissed.filter((id) => event.sessions.includes(id));
        break;
      case 'resync':
        void catchUp();
        break;
      case 'elevation_changed':
        void refreshElevation();
        break;
      case 'stopping':
        view = { kind: 'stopped' };
        break;
    }
  }

  /** Puts a conversation in the list as it is now, most recent first, unless the list has a newer copy. */
  function keep(session: Session) {
    sessions = kept(sessions, session);
  }

  function forget(id: number) {
    sessions = sessions.filter((session) => session.id !== id);
    if (selected === id) {
      selected = sessions[0]?.id ?? null;
    }
  }

  function select(id: number | null) {
    picked = true;
    selected = id;
    sessionsOpen = false;
  }

  function started(session: Session, message: Outgoing) {
    keep(session);
    start = { id: session.id, message };
    select(session.id);
  }

  async function signOutAndForget() {
    try {
      await signOut();
      view = { kind: 'sign-in', notice: 'You are signed out.' };
    } catch (reason: unknown) {
      fail(reason);
    }
  }

  onMount(() => {
    if (keepChatGptReturn()) {
      return;
    }
    const stopWatching = watchConnection();
    // A link opened again in this tab only changes the fragment, which does not load the page: load it.
    const reloadOnLink = () => /^#code=/.test(window.location.hash) && window.location.reload();
    window.addEventListener('hashchange', reloadOnLink);
    const code = takeCodeFromLink();
    if (code === null) {
      void load();
    } else {
      signIn(code)
        .then((result) =>
          load(result.ok ? null : 'The code in the link was not accepted: Kelpy may have restarted since.'),
        )
        .catch((reason: unknown) => fail(reason));
    }
    return () => {
      stopWatching();
      endEvents();
      window.removeEventListener('hashchange', reloadOnLink);
    };
  });
</script>

{#snippet unreachable()}
  Kelpy cannot be reached. This page reconnects by itself when it can. If Kelpy was stopped, start it again on the
  server and open the new link it shows.
{/snippet}

{#snippet brand()}
  <h1 class="flex shrink-0 items-center gap-2.5 px-1.5 text-[17px] font-semibold tracking-tight">
    <!-- The black mark in both themes; on the dark one a faint turquoise glow lifts it from the background. -->
    <span class="relative inline-grid size-7 shrink-0 place-items-center">
      <span class="mark-glow -inset-3" aria-hidden="true"></span>
      <img src="/brand/kelpy-light.svg" alt="" width="28" height="28" class="relative size-7 object-contain" />
    </span>
    Kelpy
  </h1>
{/snippet}

{#if view.kind === 'ready'}
  {#if minion && showConsole}
    <MinionConsole
      {minion}
      {sessions}
      {connectionsChanges}
      {activityChanges}
      onChanged={(changed) => (minion = changed)}
      onSessionChanged={keep}
      onConversations={() => (consoleShown = false)}
    />
  {:else}
  <div class="flex h-dvh overflow-hidden">
    {#if sidebarOpen}
      <aside
        class="bg-sidebar text-sidebar-foreground relative hidden max-w-[40vw] shrink-0 flex-col md:flex"
        style:width="{sidebarWidth}px"
      >
        <ResizeHandle
          label="Resize the conversations"
          panel={SIDEBAR}
          edge="right"
          width={sidebarWidth}
          onResize={(width) => (sidebarWidth = width)}
        />
        <div class="flex h-14 shrink-0 items-center px-3">
          {@render brand()}
          <Button
            variant="ghost"
            size="icon-lg"
            class="text-muted-foreground ml-auto"
            onclick={() => (sidebarOpen = false)}
            aria-label="Hide the conversations"
            title="Hide the conversations"
          >
            <PanelLeftIcon class="size-[18px]" />
          </Button>
        </div>
        <div class="min-h-0 flex-1">
          <Sessions {sessions} {selected} {waiting} loading={!listed} onSelect={select} onCreate={() => select(null)} onRenamed={keep} onDeleted={forget} />
        </div>
        {#if status}
          <p class="text-muted-foreground truncate border-t px-4 py-2.5 text-xs" title={status.home}>
            v{status.version} · {status.home}
          </p>
        {/if}
      </aside>
    {/if}

    <main class="flex min-w-0 flex-1 flex-col">
      <header class="flex h-14 shrink-0 items-center gap-1 px-3">
        <div class={cn('flex shrink-0', sidebarOpen && 'md:hidden')}>
          <Button
            variant="ghost"
            size="icon-lg"
            class="text-muted-foreground md:hidden"
            onclick={() => (sessionsOpen = true)}
            aria-label="Show the conversations"
            title="Show the conversations"
          >
            <PanelLeftIcon class="size-[18px]" />
          </Button>
          <Button
            variant="ghost"
            size="icon-lg"
            class="text-muted-foreground max-md:hidden"
            onclick={() => (sidebarOpen = true)}
            aria-label="Show the conversations"
            title="Show the conversations"
          >
            <PanelLeftIcon class="size-[18px]" />
          </Button>
          <Button
            variant="ghost"
            size="icon-lg"
            class="text-muted-foreground"
            onclick={() => select(null)}
            aria-label="New conversation"
            title="New conversation"
          >
            <SquarePenIcon class="size-[18px]" />
          </Button>
        </div>

        {#if provider?.configured}
          {@const configured = provider.configured}
          <DropdownMenu.Root>
            <DropdownMenu.Trigger>
              {#snippet child({ props })}
                <button
                  {...props}
                  type="button"
                  class="hover:bg-muted aria-expanded:bg-muted flex min-w-0 items-center gap-2 rounded-lg px-3 py-1.5"
                  title="AI provider"
                >
                  <CpuIcon class="text-primary size-4 shrink-0" />
                  <span class="truncate font-medium">{configured.model}</span>
                  {#if needed}
                    <span class="text-destructive shrink-0">{needed}</span>
                  {:else}
                    <span class="text-muted-foreground shrink-0 max-sm:hidden">{serviceName}</span>
                  {/if}
                  <ChevronDownIcon class="text-muted-foreground size-4 shrink-0" />
                </button>
              {/snippet}
            </DropdownMenu.Trigger>
            <DropdownMenu.Content class="w-72 p-1.5">
              <DropdownMenu.Label class="text-muted-foreground px-2.5 text-xs font-normal">AI provider</DropdownMenu.Label>
              <div class="bg-muted flex items-start gap-2.5 rounded-lg px-2.5 py-2">
                <CpuIcon class="text-primary mt-0.5 size-4 shrink-0" />
                <div class="min-w-0">
                  <p class="truncate text-sm font-medium">{configured.model}</p>
                  <p class="text-muted-foreground truncate text-xs">
                    {serviceName}{configured.base_url ? ` · ${configured.base_url}` : ''}
                  </p>
                  {#if needed}
                    <p class="text-destructive text-xs">{needed}</p>
                  {/if}
                </div>
                {#if !needed}
                  <CheckIcon class="text-primary mt-0.5 ml-auto size-4 shrink-0" />
                {/if}
              </div>
              {#if configured.kind === 'copilot' && !needed}
                <CopilotSummary model={configured.model} />
              {/if}
              <DropdownMenu.Item class="mt-1 px-2.5 py-2" onSelect={() => (providerOpen = true)}>
                {provider.needs === 'sign_in' ? 'Sign in' : provider.needs === 'key' ? 'Enter the API key' : 'Change provider'}
              </DropdownMenu.Item>
            </DropdownMenu.Content>
          </DropdownMenu.Root>
        {:else}
          <Button variant="ghost" class="min-w-0" onclick={() => (providerOpen = true)}>
            <CpuIcon class="text-primary" /> <span class="truncate">Choose an AI provider</span>
          </Button>
        {/if}

        <div class="ml-auto flex shrink-0 items-center gap-1">
          <Button
            variant="ghost"
            size="icon-lg"
            class="text-muted-foreground"
            onclick={() => (filesOpen = true)}
            aria-label="Files"
            title="Files: what you uploaded for Kelpy to use"
          >
            <FolderIcon class="size-[18px]" />
          </Button>
          <Button
            variant="ghost"
            size="icon-lg"
            class="text-muted-foreground"
            onclick={() => (secretsOpen = true)}
            aria-label="Secrets"
            title="Secrets: passwords and keys Kelpy uses by name, and the vault"
          >
            <KeyRoundIcon class="size-[18px]" />
          </Button>
          {#if current}
            <Button
              variant="ghost"
              size="icon-lg"
              class="text-muted-foreground aria-pressed:bg-muted aria-pressed:text-foreground"
              aria-pressed={logOpen}
              onclick={() => (logOpen = !logOpen)}
              aria-label="Command log"
              title="Command log: what Kelpy ran in this conversation"
            >
              <SquareTerminalIcon class="size-[18px]" />
            </Button>
          {/if}
          {#if !usable()}
            <span class="text-destructive flex items-center gap-2 px-2 text-sm font-medium" role="status">
              <span class="bg-destructive size-2 rounded-full" aria-hidden="true"></span>
              {connection.reachable ? 'Session ended' : 'Disconnected'}
            </span>
          {/if}
          {#if minion}
            <Button
              variant="ghost"
              size="sm"
              class="text-primary gap-1.5 rounded-full"
              title="Minion mode is on: back to its console"
              onclick={() => (consoleShown = true)}
            >
              <NetworkIcon class="size-4" /> Minion
            </Button>
          {:else if connection.reachable}
            <Button
              variant="ghost"
              size="sm"
              class="text-muted-foreground gap-1.5 rounded-full"
              title="Turn Minion mode on, as it was set last time (Minion mode in the menu to set it up)"
              disabled={minionStarting}
              onclick={startMinion}
            >
              <NetworkIcon class="size-4" /> Minion
            </Button>
          {/if}
          <ThemeToggle />
          <DropdownMenu.Root>
            <DropdownMenu.Trigger>
              {#snippet child({ props })}
                <Button
                  {...props}
                  variant="ghost"
                  size="icon-lg"
                  class="text-muted-foreground border-border rounded-full"
                  aria-label="Menu"
                  title="Lore, suggestions, Minion mode, Sign out and Stop Kelpy"
                >
                  <SlidersHorizontalIcon class="size-[17px]" />
                </Button>
              {/snippet}
            </DropdownMenu.Trigger>
            <DropdownMenu.Content align="end" class="w-72 p-1.5">
              {#if status}
                <DropdownMenu.Label class="text-muted-foreground truncate px-2.5 text-xs font-normal" title={status.home}>
                  Kelpy v{status.version} · {status.home}
                </DropdownMenu.Label>
              {/if}
              <DropdownMenu.CheckboxItem class="gap-2.5 px-2.5 py-2" checked={lore.on} onCheckedChange={showLore}>
                <BookOpenIcon /> Show lore while Kelpy thinks
              </DropdownMenu.CheckboxItem>
              <DropdownMenu.CheckboxItem
                class="items-start gap-2.5 px-2.5 py-2"
                checked={suggestions}
                onCheckedChange={(on) => void changeSuggestions(on)}
              >
                <SparklesIcon class="mt-0.5" />
                <span>
                  Suggest the next message
                  <span class="text-muted-foreground block text-xs">
                    One more request to the model after each answer. For every conversation.
                  </span>
                </span>
              </DropdownMenu.CheckboxItem>
              <DropdownMenu.Separator />
              <DropdownMenu.Item
                class="items-start gap-2.5 px-2.5 py-2"
                onSelect={() => (minion ? (consoleShown = true) : (minionOpen = true))}
              >
                <NetworkIcon class="mt-0.5" />
                <span>
                  Minion mode{minion ? ': on' : '…'}
                  <span class="text-muted-foreground block text-xs">
                    {minion
                      ? "Back to its console."
                      : "Let another Kelpy or an MCP client use this Kelpy's tools: choose how it starts. Minion, at the top, starts it as set last time."}
                  </span>
                </span>
              </DropdownMenu.Item>
              <DropdownMenu.Separator />
              <DropdownMenu.Item class="gap-2.5 px-2.5 py-2" onSelect={signOutAndForget}>
                <LogOutIcon /> Sign out
              </DropdownMenu.Item>
              <DropdownMenu.Separator />
              <DropdownMenu.Item class="gap-2.5 px-2.5 py-2" variant="destructive" onSelect={() => (stopOpen = true)}>
                <PowerIcon /> Stop Kelpy
              </DropdownMenu.Item>
            </DropdownMenu.Content>
          </DropdownMenu.Root>
        </div>
      </header>

      {#if !usable()}
        <div class="mx-auto w-full max-w-conversation px-4 pb-2">
          <Alert.Root variant="destructive">
            <Alert.Description>
              {#if connection.reachable}
                This page's session has ended: Kelpy has started again, or this browser was signed out. Open the link
                shown in the terminal where Kelpy runs. Text not sent yet stays in the message box.
              {:else}
                {@render unreachable()}
              {/if}
            </Alert.Description>
          </Alert.Root>
        </div>
      {/if}
      {#if current}
        <Chat
          bind:this={chat}
          session={current}
          start={start?.id === current.id ? start.message : null}
          onStarted={() => (start = null)}
          onChanged={keep}
          onOpenProvider={() => (providerOpen = true)}
          log={logOpen}
          onCloseLog={() => (logOpen = false)}
        />
      {:else if !listed && !picked}
        <p class="text-muted-foreground mx-auto w-full max-w-conversation px-4 pt-8 text-sm" role="status">
          Opening the most recent conversation…
        </p>
      {:else}
        <NewConversation onCreated={started} />
      {/if}
    </main>
  </div>
  {/if}

  {#if provider}
    <ProviderDialog bind:open={providerOpen} info={provider} {afterChatGpt} onSaved={(info) => (provider = info)} />
  {/if}
  <StopDialog bind:open={stopOpen} onStopped={() => (view = { kind: 'stopped' })} />
  <SecretsDialog bind:open={secretsOpen} {sessions} changes={secretsChanges} />
  <FilesDialog bind:open={filesOpen} changes={filesChanges} />
  <ConnectionDialog changes={connectionsChanges} />
  <MinionDialog bind:open={minionOpen} onChanged={(view) => (minion = view)} />
  <RestartDialog />
  {#if waitingElsewhere.length > 0 && !showConsole}
    {@const first = sessions.find((session) => session.id === waitingElsewhere[0])}
    <div
      role="status"
      class="bg-popover fixed top-16 right-4 z-50 flex max-w-sm gap-3 rounded-xl border p-4 shadow-lg"
    >
      <BellRingIcon class="mt-0.5 text-amber-600 dark:text-amber-400 size-5 shrink-0" />
      <div class="min-w-0">
        <p class="font-medium">
          {waitingElsewhere.length === 1 ? 'An action waits for your approval' : `Actions wait for your approval in ${waitingElsewhere.length} conversations`}
        </p>
        <p class="text-muted-foreground mt-1 truncate text-sm">In “{first?.title}”.</p>
        <Button size="sm" class="mt-2" onclick={() => select(waitingElsewhere[0])}>Open</Button>
      </div>
      <button
        type="button"
        aria-label="Close"
        onclick={() => (waitingDismissed = [...waitingDismissed, ...waitingElsewhere])}
        class="text-muted-foreground hover:bg-muted hover:text-foreground -mt-1 -mr-1 inline-flex size-7 shrink-0 items-center justify-center rounded-md"
      >
        <XIcon class="size-4" />
      </button>
    </div>
  {/if}
  {#if restartedNotice}
    <div
      role="status"
      class="bg-popover fixed right-4 bottom-4 z-50 flex max-w-sm gap-3 rounded-xl border p-4 shadow-lg"
    >
      <ShieldCheckIcon class="text-primary mt-0.5 size-5 shrink-0" />
      <div>
        <p class="font-medium">Kelpy runs as administrator</p>
        <p class="text-muted-foreground mt-1 text-sm">
          Restarted with your consent. Conversations, keys and secrets are as before.
        </p>
      </div>
      <button
        type="button"
        aria-label="Close"
        onclick={() => (restartedNotice = false)}
        class="text-muted-foreground hover:bg-muted hover:text-foreground -mt-1 -mr-1 inline-flex size-7 shrink-0 items-center justify-center rounded-md"
      >
        <XIcon class="size-4" />
      </button>
    </div>
  {/if}
  <Dialog.Root bind:open={sessionsOpen}>
    <Dialog.Content class="bg-sidebar flex h-[80dvh] flex-col gap-0 p-0">
      <Dialog.Title class="sr-only">Conversations</Dialog.Title>
      <div class="min-h-0 flex-1 pt-12">
        <Sessions {sessions} {selected} {waiting} loading={!listed} onSelect={select} onCreate={() => select(null)} onRenamed={keep} onDeleted={forget} />
      </div>
    </Dialog.Content>
  </Dialog.Root>
{:else}
  <div class="flex h-dvh flex-col">
    <header class="flex h-14 shrink-0 items-center px-3">
      {@render brand()}
      <div class="ml-auto"><ThemeToggle /></div>
    </header>
    {#if view.kind === 'stopped'}
      <main class="text-muted-foreground p-8">
        <p class="text-foreground text-lg font-medium">Kelpy has stopped.</p>
        <p class="mt-1 text-sm">You can close this page. To use Kelpy again, start it on the server.</p>
      </main>
    {:else if view.kind === 'sign-in'}
      <main class="px-4"><SignIn notice={view.notice} onSignedIn={() => load()} /></main>
    {:else if view.kind === 'error'}
      <main class="text-destructive p-8">{view.message}</main>
    {:else if !connection.reachable}
      <main class="text-muted-foreground p-8">{@render unreachable()}</main>
    {:else}
      <main class="text-muted-foreground p-8">Connecting…</main>
    {/if}
  </div>
{/if}
