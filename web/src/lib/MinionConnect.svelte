<script lang="ts">
  import CopyIcon from '@lucide/svelte/icons/copy';
  import CheckIcon from '@lucide/svelte/icons/check';
  import DownloadIcon from '@lucide/svelte/icons/download';
  import { Button } from '$lib/components/ui/button';
  import { describe, renewMinionToken, type MinionView } from './api';
  import { copyText } from './clipboard';
  import { download } from './download';

  /** How a client connects to this minion: its addresses, the token, the certificate, and the lines for clients. */
  interface Props {
    minion: MinionView;
    onChanged: (minion: MinionView | null) => void;
    onError: (error: string | null) => void;
  }

  let { minion, onChanged, onError }: Props = $props();

  let busy = $state(false);
  let shownToken = $state(false);
  let copied = $state<string | null>(null);
  let client = $state<'claude' | 'codex'>('claude');

  const url = $derived(minion.urls[0] ?? '');
  /** A name for the server in the clients' configuration, from the first address. */
  const name = $derived.by(() => {
    try {
      return `kelpy-${new URL(url).hostname.replace(/[^A-Za-z0-9-]/g, '-')}`;
    } catch {
      return 'kelpy-minion';
    }
  });
  const claudeCode = $derived(
    `claude mcp add --transport http ${name} ${url} --header "Authorization: Bearer ${minion.token}"`,
  );
  const codex = $derived(`[mcp_servers.${name}]\nurl = "${url}"\nbearer_token_env_var = "KELPY_MINION_TOKEN"`);

  async function renew() {
    busy = true;
    onError(null);
    try {
      onChanged(await renewMinionToken());
    } catch (reason: unknown) {
      onError(describe(reason));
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

<div class="grid min-w-0 gap-3 text-sm">
  <div class="grid min-w-0 gap-1">
    <span class="minion-label">Address</span>
    {#each minion.urls as address (address)}
      <div class="flex min-w-0 items-center gap-1">
        <code class="minion-code min-w-0 flex-1 truncate" title={address}>{address}</code>
        {@render copyButton(address, address)}
      </div>
    {/each}
  </div>
  <div class="grid min-w-0 gap-1">
    <span class="minion-label">Token</span>
    <div class="flex min-w-0 items-center gap-1">
      <code class="minion-code min-w-0 flex-1 truncate">{shownToken ? minion.token : '•'.repeat(32)}</code>
      <Button variant="ghost" size="sm" onclick={() => (shownToken = !shownToken)}>{shownToken ? 'Hide' : 'Show'}</Button>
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
    <p class="minion-hint">The same at every start, until you replace it.</p>
  </div>
  <div class="grid min-w-0 gap-1">
    <span class="minion-label">Certificate</span>
    {#if minion.local}
      <p class="minion-hint">
        None: on this computer only, over plain HTTP, as started with --minion-local. Clients reach it through an SSH
        tunnel, which encrypts the connection, such as <code>ssh -L {minion.port}:127.0.0.1:{minion.port}</code>.
      </p>
    {:else}
      <p class="font-mono text-xs break-all">SHA-256 {minion.fingerprint}</p>
      {#if minion.ca_pem}
        <div class="flex flex-wrap items-center gap-2">
          <Button variant="outline" size="sm" onclick={() => download('kelpy-minion-ca.pem', minion.ca_pem ?? '', 'application/x-pem-file')}>
            <DownloadIcon /> Download the minion's CA
          </Button>
          <span class="minion-hint">
            Clients trust it once: <code>NODE_EXTRA_CA_CERTS</code> for Claude Code, <code>CODEX_CA_CERTIFICATE</code> for
            Codex.
          </span>
        </div>
      {:else}
        <p class="minion-hint">Your own certificate, as given with --minion-cert.</p>
      {/if}
    {/if}
  </div>
  <div class="grid min-w-0 gap-1.5">
    <div class="flex gap-1" role="tablist" aria-label="Client">
      <button type="button" role="tab" aria-selected={client === 'claude'} class="minion-tab" onclick={() => (client = 'claude')}>
        Claude Code
      </button>
      <button type="button" role="tab" aria-selected={client === 'codex'} class="minion-tab" onclick={() => (client = 'codex')}>
        Codex
      </button>
    </div>
    {#if client === 'claude'}
      <div class="flex min-w-0 items-start gap-1">
        <pre class="minion-code min-w-0 flex-1 overflow-x-auto whitespace-pre-wrap">{shownToken
            ? claudeCode
            : claudeCode.replace(minion.token, '<token>')}</pre>
        {@render copyButton('Claude Code command', claudeCode)}
      </div>
    {:else}
      <span class="minion-hint">In <code>~/.codex/config.toml</code>, with the token in <code>KELPY_MINION_TOKEN</code>:</span>
      <div class="flex min-w-0 items-start gap-1">
        <pre class="minion-code min-w-0 flex-1 overflow-x-auto">{codex}</pre>
        {@render copyButton('Codex configuration', codex)}
      </div>
    {/if}
  </div>
</div>
