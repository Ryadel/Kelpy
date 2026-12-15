<script lang="ts">
  import { untrack } from 'svelte';
  import * as Alert from '$lib/components/ui/alert';
  import { Button } from '$lib/components/ui/button';
  import * as Dialog from '$lib/components/ui/dialog';
  import { Input } from '$lib/components/ui/input';
  import { Switch } from '$lib/components/ui/switch';
  import {
    describe,
    fetchMinionModes,
    fetchMinionSettings,
    saveMinionModes,
    setMinion,
    type Access,
    type Approval,
    type MinionSettings,
    type MinionView,
  } from './api';
  import MinionModes from './MinionModes.svelte';

  /**
   * Turns Minion mode on, with what new clients start with and, under Advanced, how it starts: port, connection,
   * addresses, networks let in without asking, closing, the address clients use. Kept for the next start. Once on,
   * the console takes the page.
   */
  interface Props {
    open: boolean;
    onChanged: (minion: MinionView | null) => void;
  }

  let { open = $bindable(), onChanged }: Props = $props();

  let busy = $state(false);
  let error = $state<string | null>(null);
  let access = $state<Access>('read_only');
  let approval = $state<Approval>('ask');
  let advanced = $state(false);
  /** The settings as loaded, sent back as changed below. */
  let settings = $state<MinionSettings | null>(null);
  let port = $state('7439');
  let connection = $state<'ca' | 'own' | 'local'>('ca');
  let certificate = $state('');
  let key = $state('');
  let names = $state('');
  let allowed = $state('');
  let closing = $state('3600');
  let confirmAll = $state(false);
  let trustNew = $state(false);
  let address = $state('');

  // What new clients start with, and how it starts: as chosen at Kelpy's start, or the last time.
  $effect(() => {
    if (open) untrack(() => void load());
  });

  async function load() {
    try {
      ({ access, approval } = await fetchMinionModes());
    } catch {
      // The restrictive default stays.
    }
    try {
      const loaded = await fetchMinionSettings();
      settings = loaded;
      port = String(loaded.port);
      connection = loaded.local ? 'local' : loaded.certificate ? 'own' : 'ca';
      [certificate, key] = loaded.certificate ?? ['', ''];
      names = loaded.names.join(', ');
      allowed = loaded.allowed.join(', ');
      closing = loaded.idle_close === null ? 'never' : String(loaded.idle_close);
      confirmAll = loaded.confirm;
      trustNew = loaded.trust_new ?? false;
      address = loaded.address ?? '';
    } catch {
      // As last chosen, on the server's side.
    }
  }

  const list = (text: string) =>
    text
      .split(/[\s,]+/)
      .map((item) => item.trim())
      .filter(Boolean);

  /** The settings as chosen here; none if they were not loaded, and the server's own are used. */
  function chosen(): MinionSettings | undefined {
    if (!settings) return undefined;
    return {
      port: Number.parseInt(port, 10) || 0,
      local: connection === 'local',
      certificate: connection === 'own' ? [certificate.trim(), key.trim()] : null,
      names: connection === 'local' ? [] : list(names),
      allowed: list(allowed),
      idle_close: closing === 'never' ? null : Number.parseInt(closing, 10),
      confirm: confirmAll,
      trust_new: trustNew,
      address: address.trim() || null,
    };
  }

  /** When it closes without calls, as said in the firewall note: "after 4 hours without calls, ", or nothing. */
  const closingAfter = $derived(
    closing === 'never' ? '' : `after ${{ '3600': '1 hour', '14400': '4 hours', '28800': '8 hours' }[closing] ?? 'a while'} without calls, `,
  );

  async function turnOn() {
    busy = true;
    error = null;
    try {
      await saveMinionModes({ access, approval });
      onChanged(await setMinion(true, chosen()));
      open = false;
    } catch (reason: unknown) {
      error = describe(reason);
    } finally {
      busy = false;
    }
  }
</script>

<!--
  At most the browser's height: the title, the firewall note and the buttons stay in sight, the middle scrolls.
-->
<Dialog.Root bind:open>
  <Dialog.Content class="flex max-h-[calc(100dvh-3rem)] flex-col gap-0 p-0 sm:max-w-xl">
    <Dialog.Header class="border-b px-5 pt-5 pb-3">
      <Dialog.Title class="flex items-center gap-2.5">
        <span class="minion-pill">MINION</span> Turn on Minion mode
      </Dialog.Title>
      <Dialog.Description>
        Another Kelpy, or an MCP client such as Claude Code or Codex, uses this Kelpy's tools on this computer, with an
        access token you give it. No AI model runs here: each client's own model decides what to do.
      </Dialog.Description>
    </Dialog.Header>

    <div class="min-h-0 flex-1 overflow-y-auto px-5">
      <div class="grid gap-2 py-3 text-sm">
        <span class="minion-label">New clients start with</span>
        <MinionModes label="New clients" {access} {approval} disabled={busy} onChange={(a, b) => ((access = a), (approval = b))} />
        <p class="text-muted-foreground text-xs">Restrictive by default. You change each client's on its row once it connects.</p>
        <label class="flex items-start gap-2">
          <Switch class="mt-0.5" bind:checked={trustNew} disabled={busy} aria-label="Full trust for every new client" />
          <span class="grid gap-0.5">
            <span>Full trust for every new client</span>
            <span class={trustNew ? 'text-xs text-amber-600 dark:text-amber-400' : 'text-muted-foreground text-xs'}>
              Every command issued by each client runs without asking, including: SSH, the firewall, the network, boot
              files, reboots, removing packages, deleting files, files that may hold secrets, etc.
            </span>
          </span>
        </label>
      </div>

      <details class="border-t py-3 text-sm" bind:open={advanced}>
        <summary class="cursor-pointer font-medium">Advanced</summary>

        <fieldset class="mt-3 grid gap-2">
          <legend class="minion-label float-left w-full">Connection</legend>
          <label class="flex items-center gap-2 text-xs">
            <input type="radio" name="minion-connection" value="ca" bind:group={connection} disabled={busy} />
            HTTPS with the minion's own CA, which clients trust once
          </label>
          <label class="flex items-center gap-2 text-xs">
            <input type="radio" name="minion-connection" value="own" bind:group={connection} disabled={busy} />
            HTTPS with your certificate, such as one from Let's Encrypt
          </label>
          <label class="flex items-center gap-2 text-xs">
            <input type="radio" name="minion-connection" value="local" bind:group={connection} disabled={busy} />
            This computer only, over plain HTTP, for clients through an SSH tunnel
          </label>
          {#if connection === 'own'}
            <div class="grid gap-1">
              <Input class="h-8" placeholder="Certificate chain (PEM file on this computer)" bind:value={certificate} disabled={busy} />
              <Input class="h-8" placeholder="Its private key (PEM file)" bind:value={key} disabled={busy} />
            </div>
          {/if}
          <div class="grid grid-cols-[7rem_minmax(0,1fr)] gap-2.5">
            <label class="grid gap-1">
              <span class="text-xs font-medium">Port</span>
              <Input class="h-8" inputmode="numeric" bind:value={port} disabled={busy} />
            </label>
            <label class="grid gap-1">
              <span class="text-xs font-medium">Minion URL</span>
              <Input
                class="h-8"
                placeholder={connection === 'local' ? 'http://localhost:<tunnel port>/mcp' : 'https://server.example:7439/mcp'}
                bind:value={address}
                disabled={busy}
              />
            </label>
          </div>
          <span class="text-muted-foreground text-xs">
            The URL clients use; empty: the first address of this computer. Through an SSH tunnel: the tunnel's port on
            their side.
          </span>
          {#if connection !== 'local'}
            <label class="grid gap-1">
              <span class="text-xs font-medium">Other addresses of this computer</span>
              <Input class="h-8" placeholder="A public address behind NAT, such as 203.0.113.7" bind:value={names} disabled={busy} />
              <span class="text-muted-foreground text-xs">Those it cannot see itself; a name needs none.</span>
            </label>
          {/if}
        </fieldset>

        <fieldset class="mt-3 grid gap-2 border-t pt-3">
          <legend class="minion-label float-left w-full">Who gets in</legend>
          <label class="flex items-center gap-2 text-xs">
            <Switch bind:checked={confirmAll} disabled={busy} aria-label="Manually confirm each client" />
            Manually confirm each client
          </label>
          <label class="grid gap-1">
            <span class="text-xs font-medium">Let in without confirming, from</span>
            <Input class="h-8" placeholder="Addresses or networks, such as 127.0.0.1 or 192.0.2.0/24" bind:value={allowed} disabled={busy} />
            <span class="text-muted-foreground text-xs">These still need an access token.</span>
          </label>
        </fieldset>

        <fieldset class="mt-3 grid gap-2 border-t pt-3">
          <legend class="minion-label float-left w-full">Closing</legend>
          <label class="flex flex-wrap items-center gap-2">
            <span class="text-xs font-medium">Close without calls after</span>
            <select class="h-8 w-48 rounded-md border bg-transparent px-2 text-sm" bind:value={closing} disabled={busy}>
              <option value="3600">1 hour</option>
              <option value="14400">4 hours</option>
              <option value="28800">8 hours</option>
              <option value="never">Never, while Kelpy runs</option>
            </select>
          </label>
        </fieldset>
      </details>
    </div>

    <div class="grid gap-3 border-t px-5 pt-3 pb-4">
      <p class="rounded-lg border border-amber-500/40 bg-amber-500/5 px-3 py-2 text-xs text-amber-800 dark:text-amber-200">
        {#if connection === 'local'}
          A port opens on this computer only: clients reach it through an SSH tunnel.
        {:else}
          A port reachable from the network opens: let only the computers that should connect reach it, in the firewall.
        {/if}
        It closes {closingAfter}when you turn it off, or when Kelpy stops.
      </p>
      {#if error}
        <Alert.Root variant="destructive">
          <Alert.Description>{error}</Alert.Description>
        </Alert.Root>
      {/if}
      <div class="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
        <Button variant="outline" onclick={() => (open = false)}>Cancel</Button>
        <Button class="minion-button" disabled={busy} onclick={turnOn}>Turn on</Button>
      </div>
    </div>
  </Dialog.Content>
</Dialog.Root>
