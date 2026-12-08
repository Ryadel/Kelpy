<script lang="ts">
  import { untrack } from 'svelte';
  import * as Alert from '$lib/components/ui/alert';
  import { Button } from '$lib/components/ui/button';
  import * as Dialog from '$lib/components/ui/dialog';
  import {
    describe,
    fetchMinionModes,
    saveMinionModes,
    setMinion,
    type Access,
    type Approval,
    type MinionView,
  } from './api';
  import MinionModes from './MinionModes.svelte';

  /** Turns Minion mode on, with what new clients start with. Once on, the console takes the page. */
  interface Props {
    open: boolean;
    onChanged: (minion: MinionView | null) => void;
  }

  let { open = $bindable(), onChanged }: Props = $props();

  let busy = $state(false);
  let error = $state<string | null>(null);
  let access = $state<Access>('read_only');
  let approval = $state<Approval>('ask');

  // What new clients start with now: as chosen at Kelpy's start, or the last time.
  $effect(() => {
    if (open) untrack(() => void loadModes());
  });

  async function loadModes() {
    try {
      ({ access, approval } = await fetchMinionModes());
    } catch {
      // The restrictive default stays.
    }
  }

  async function turnOn() {
    busy = true;
    error = null;
    try {
      await saveMinionModes({ access, approval });
      onChanged(await setMinion(true));
      open = false;
    } catch (reason: unknown) {
      error = describe(reason);
    } finally {
      busy = false;
    }
  }
</script>

<Dialog.Root bind:open>
  <Dialog.Content class="sm:max-w-xl">
    <Dialog.Header>
      <Dialog.Title class="flex items-center gap-2.5">
        <span class="minion-pill">MINION</span> Turn on Minion mode
      </Dialog.Title>
      <Dialog.Description>
        Another Kelpy, or an MCP client such as Claude Code or Codex, uses this Kelpy's tools on this computer. Each
        client is asked about first. Minion mode uses no AI model and consumes no tokens: each client's own model decides
        what to do.
      </Dialog.Description>
    </Dialog.Header>

    <div class="grid gap-2 text-sm">
      <span class="font-medium">New clients start with</span>
      <MinionModes label="New clients" {access} {approval} disabled={busy} onChange={(a, b) => ((access = a), (approval = b))} />
      <p class="text-muted-foreground text-xs">
        Restrictive by default: Read-only and Ask. With Full and Auto, a client that can ask its user, such as Claude
        Code, gets the approvals still needed there, and nothing waits on this computer. You change each client's on
        its row once it connects.
      </p>
    </div>
    <p class="rounded-lg border border-amber-500/40 bg-amber-500/5 px-3 py-2 text-xs text-amber-800 dark:text-amber-200">
      A port that can be reached from the network opens: let only the computers that should connect reach it, in the
      firewall. It closes after an hour without calls, when you turn it off, or when Kelpy stops.
    </p>

    {#if error}
      <Alert.Root variant="destructive">
        <Alert.Description>{error}</Alert.Description>
      </Alert.Root>
    {/if}
    <Dialog.Footer>
      <Button variant="outline" onclick={() => (open = false)}>Cancel</Button>
      <Button class="minion-button" disabled={busy} onclick={turnOn}>Turn on</Button>
    </Dialog.Footer>
  </Dialog.Content>
</Dialog.Root>
