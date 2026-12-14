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

<Dialog.Root bind:open>
  <Dialog.Content class="sm:max-w-xl">
    <Dialog.Header>
      <Dialog.Title class="flex items-center gap-2.5">
        <span class="minion-pill">MINION</span> Turn on Minion mode
      </Dialog.Title>
      <Dialog.Description>
        Another Kelpy, or an MCP client such as Claude Code or Codex, uses this Kelpy's tools on this computer, with the
        token of an access you give it. Minion mode uses no AI model and consumes no tokens: each client's own model
        decides what to do.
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
      <label class="flex items-start gap-2">
        <Switch class="mt-0.5" bind:checked={trustNew} disabled={busy} aria-label="Full trust for every new client" />
        <span class="grid gap-0.5">
          <span class="font-medium">Full trust for every new client</span>
          <span class={trustNew ? 'text-xs text-amber-600 dark:text-amber-400' : 'text-muted-foreground text-xs'}>
            Every call of each client runs without asking you, the actions that always ask included: SSH, the firewall,
            the network, boot files, reboots, removing packages, deleting files, files that may hold secrets. Only for
            clients you watch. You take it back on a client's row, or here for the clients to come.
          </span>
        </span>
      </label>
    </div>
    <details class="grid gap-2 text-sm" bind:open={advanced}>
      <summary class="cursor-pointer font-medium">Advanced</summary>
      <div class="mt-2 grid gap-3">
        <label class="grid gap-1">
          <span class="text-xs font-medium">Port</span>
          <Input class="h-8 w-28" inputmode="numeric" bind:value={port} disabled={busy} />
        </label>
        <fieldset class="grid gap-1">
          <legend class="text-xs font-medium">Connection</legend>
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
        </fieldset>
        {#if connection === 'own'}
          <div class="grid gap-1">
            <Input class="h-8" placeholder="Certificate chain (PEM file on this computer)" bind:value={certificate} disabled={busy} />
            <Input class="h-8" placeholder="Its private key (PEM file)" bind:value={key} disabled={busy} />
          </div>
        {/if}
        {#if connection !== 'local'}
          <label class="grid gap-1">
            <span class="text-xs font-medium">Other addresses of this computer</span>
            <Input class="h-8" placeholder="A public address behind NAT, such as 203.0.113.7" bind:value={names} disabled={busy} />
            <span class="text-muted-foreground text-xs">Those it cannot see itself; a name needs none.</span>
          </label>
        {/if}
        <label class="grid gap-1">
          <span class="text-xs font-medium">Address clients use</span>
          <Input
            class="h-8"
            placeholder={connection === 'local' ? 'http://localhost:<tunnel port>/mcp' : 'https://server.example:7439/mcp'}
            bind:value={address}
            disabled={busy}
          />
          <span class="text-muted-foreground text-xs">
            In the lines and instructions for clients. Through an SSH tunnel, with the tunnel's port on their side. Empty:
            the first address of this computer.
          </span>
        </label>
        <label class="flex items-center gap-2 text-xs">
          <Switch bind:checked={confirmAll} disabled={busy} aria-label="Confirm each new client" />
          Confirm each new client, whatever its access (as for a new SSH host)
        </label>
        <label class="grid gap-1">
          <span class="text-xs font-medium">Let in without confirming, from</span>
          <Input class="h-8" placeholder="Addresses or networks, such as 127.0.0.1 or 192.0.2.0/24" bind:value={allowed} disabled={busy} />
          <span class="text-muted-foreground text-xs">When confirming: these still need an access's token.</span>
        </label>
        <label class="grid gap-1">
          <span class="text-xs font-medium">Close without calls after</span>
          <select class="h-8 w-40 rounded-md border bg-transparent px-2 text-sm" bind:value={closing} disabled={busy}>
            <option value="3600">1 hour</option>
            <option value="14400">4 hours</option>
            <option value="28800">8 hours</option>
            <option value="never">Never, while Kelpy runs</option>
          </select>
        </label>
      </div>
    </details>
    <p class="rounded-lg border border-amber-500/40 bg-amber-500/5 px-3 py-2 text-xs text-amber-800 dark:text-amber-200">
      {#if connection === 'local'}
        A port opens on this computer only: clients reach it through an SSH tunnel.
      {:else}
        A port that can be reached from the network opens: let only the computers that should connect reach it, in the
        firewall.
      {/if}
      It closes {closing === 'never' ? '' : 'after a while without calls, '}when you turn it off, or when Kelpy stops.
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
