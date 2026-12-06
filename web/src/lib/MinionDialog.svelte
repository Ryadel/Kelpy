<script lang="ts">
  import { untrack } from 'svelte';
  import CopyIcon from '@lucide/svelte/icons/copy';
  import CheckIcon from '@lucide/svelte/icons/check';
  import DownloadIcon from '@lucide/svelte/icons/download';
  import * as Alert from '$lib/components/ui/alert';
  import { Button } from '$lib/components/ui/button';
  import * as Dialog from '$lib/components/ui/dialog';
  import { describe, fetchConnections, renewMinionToken, setMinion, type MinionView, type RemoteConnection } from './api';
  import { copyText } from './clipboard';
  import { download } from './download';

  interface Props {
    open: boolean;
    minion: MinionView | null;
    /** Counts the changes of the connections Kelpy announced: the clients are read again. */
    changes: number;
    onChanged: (minion: MinionView | null) => void;
  }

  let { open = $bindable(), minion, changes, onChanged }: Props = $props();

  let busy = $state(false);
  let error = $state<string | null>(null);
  let shownToken = $state(false);
  let copied = $state<string | null>(null);
  let clients = $state<RemoteConnection[]>([]);

  const url = $derived(minion?.urls[0] ?? '');
  /** A name for the server in the clients' configuration, from the first address. */
  const name = $derived.by(() => {
    try {
      return `kelpy-${new URL(url).hostname.replace(/[^A-Za-z0-9-]/g, '-')}`;
    } catch {
      return 'kelpy-minion';
    }
  });
  const claudeCode = $derived(
    `claude mcp add --transport http ${name} ${url} --header "Authorization: Bearer ${minion?.token ?? ''}"`,
  );
  const codex = $derived(
    `[mcp_servers.${name}]\nurl = "${url}"\nbearer_token_env_var = "KELPY_MINION_TOKEN"`,
  );

  $effect(() => {
    void changes;
    void minion;
    if (open) untrack(() => void loadClients());
  });

  async function loadClients() {
    try {
      clients = (await fetchConnections()).open.filter((connection) => connection.kind === 'minion');
    } catch {
      // Read again at the next change.
    }
  }

  async function turn(on: boolean) {
    busy = true;
    error = null;
    try {
      onChanged(await setMinion(on));
      shownToken = false;
    } catch (reason: unknown) {
      error = describe(reason);
    } finally {
      busy = false;
    }
  }

  async function renew() {
    busy = true;
    error = null;
    try {
      onChanged(await renewMinionToken());
    } catch (reason: unknown) {
      error = describe(reason);
    } finally {
      busy = false;
    }
  }

  async function copy(what: string, text: string) {
    if (await copyText(text)) {
      copied = what;
      setTimeout(() => {
        if (copied === what) copied = null;
      }, 1500);
    }
  }
</script>

{#snippet copyButton(what: string, text: string)}
  <Button variant="ghost" size="icon-sm" class="shrink-0" aria-label={`Copy the ${what}`} title={`Copy the ${what}`} onclick={() => copy(what, text)}>
    {#if copied === what}<CheckIcon />{:else}<CopyIcon />{/if}
  </Button>
{/snippet}

<Dialog.Root bind:open>
  <Dialog.Content class="sm:max-w-2xl">
    <Dialog.Header>
      <Dialog.Title>{minion ? 'Minion mode is on' : 'Minion mode'}</Dialog.Title>
      <Dialog.Description>
        Another Kelpy, or an MCP client such as Claude Code or Codex, uses this Kelpy's tools on this computer, as
        Kelpy's model would. Each client sends the token and waits for your approval here. Its calls show in a
        conversation of its own, whose System access and Approval mode you set as in any other (a new one starts
        Read-only, asking for each action); an action that asks can be answered here or, when the client can ask its
        user, there.
      </Dialog.Description>
    </Dialog.Header>

    {#if !minion}
      <p class="text-sm">
        A port that can be reached from the network opens: let only the computers that should connect reach it, in the
        firewall. It closes after an hour without calls, when you turn it off, or when Kelpy stops.
      </p>
    {:else}
      <div class="grid min-w-0 gap-4 text-sm">
        <div class="grid min-w-0 gap-1">
          <span class="text-muted-foreground text-xs font-medium">Address</span>
          {#each minion.urls as address (address)}
            <div class="flex min-w-0 items-center gap-1">
              <code class="bg-muted min-w-0 flex-1 truncate rounded px-2 py-1 text-xs" title={address}>{address}</code>
              {@render copyButton(address, address)}
            </div>
          {/each}
        </div>
        <div class="grid min-w-0 gap-1">
          <span class="text-muted-foreground text-xs font-medium">Token</span>
          <div class="flex min-w-0 items-center gap-1">
            <code class="bg-muted min-w-0 flex-1 truncate rounded px-2 py-1 text-xs">
              {shownToken ? minion.token : '•'.repeat(32)}
            </code>
            <Button variant="ghost" size="sm" onclick={() => (shownToken = !shownToken)}>
              {shownToken ? 'Hide' : 'Show'}
            </Button>
            {@render copyButton('token', minion.token)}
            <Button
              variant="ghost"
              size="sm"
              disabled={busy}
              title="Replace the token: the clients connected are dropped, and need the new one"
              onclick={renew}
            >
              New token
            </Button>
          </div>
          <p class="text-muted-foreground text-xs">The same at every start, until you replace it.</p>
        </div>
        <div class="grid min-w-0 gap-1">
          <span class="text-muted-foreground text-xs font-medium">Certificate</span>
          {#if minion.local}
            <p class="text-muted-foreground text-xs">
              None: on this computer only, over plain HTTP, as started with --minion-local. Clients reach it through an
              SSH tunnel, which encrypts the connection, such as <code>ssh -L {minion.port}:127.0.0.1:{minion.port}</code>.
            </p>
          {:else}
          <p class="font-mono text-xs break-all">SHA-256 {minion.fingerprint}</p>
          {#if minion.ca_pem}
            <div class="flex flex-wrap items-center gap-2">
              <Button variant="outline" size="sm" onclick={() => download('kelpy-minion-ca.pem', minion.ca_pem ?? '', 'application/x-pem-file')}>
                <DownloadIcon /> Download the minion's CA
              </Button>
              <span class="text-muted-foreground text-xs">
                Clients trust it once: <code>NODE_EXTRA_CA_CERTS</code> for Claude Code, <code>CODEX_CA_CERTIFICATE</code>
                for Codex.
              </span>
            </div>
          {:else}
            <p class="text-muted-foreground text-xs">Your own certificate, as given with --minion-cert.</p>
          {/if}
          {/if}
        </div>
        <div class="grid min-w-0 gap-1">
          <span class="text-muted-foreground text-xs font-medium">Claude Code</span>
          <div class="flex min-w-0 items-start gap-1">
            <pre class="bg-muted min-w-0 flex-1 overflow-x-auto rounded px-2 py-1 text-xs">{shownToken ? claudeCode : claudeCode.replace(minion.token, '<token>')}</pre>
            {@render copyButton('Claude Code command', claudeCode)}
          </div>
          <span class="text-muted-foreground text-xs">Codex, in <code>~/.codex/config.toml</code>, with the token in <code>KELPY_MINION_TOKEN</code>:</span>
          <div class="flex min-w-0 items-start gap-1">
            <pre class="bg-muted min-w-0 flex-1 overflow-x-auto rounded px-2 py-1 text-xs">{codex}</pre>
            {@render copyButton('Codex configuration', codex)}
          </div>
        </div>
        <div class="grid min-w-0 gap-1">
          <span class="text-muted-foreground text-xs font-medium">Clients allowed</span>
          {#if clients.length === 0}
            <p class="text-muted-foreground text-xs">None yet.</p>
          {:else}
            {#each clients as client (client.id)}
              <p class="text-xs break-all">{client.user} from {client.address}</p>
            {/each}
          {/if}
        </div>
        {#if minion.allowed.length > 0}
          <p class="text-muted-foreground text-xs">
            Clients from {minion.allowed.join(', ')} connect without asking, with the token.
          </p>
        {/if}
        {#if minion.idle_close}
          <p class="text-muted-foreground text-xs">
            Closes after {Math.round(minion.idle_close / 60)} minutes without calls.
          </p>
        {/if}
      </div>
    {/if}

    {#if error}
      <Alert.Root variant="destructive">
        <Alert.Description>{error}</Alert.Description>
      </Alert.Root>
    {/if}
    <Dialog.Footer>
      {#if minion}
        <Button variant="outline" disabled={busy} onclick={() => turn(false)}>Turn off</Button>
        <Button onclick={() => (open = false)}>Close</Button>
      {:else}
        <Button variant="outline" onclick={() => (open = false)}>Cancel</Button>
        <Button disabled={busy} onclick={() => turn(true)}>Turn on Minion mode</Button>
      {/if}
    </Dialog.Footer>
  </Dialog.Content>
</Dialog.Root>
