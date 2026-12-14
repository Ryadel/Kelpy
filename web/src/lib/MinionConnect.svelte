<script lang="ts">
  import CopyIcon from '@lucide/svelte/icons/copy';
  import BotIcon from '@lucide/svelte/icons/bot';
  import CheckIcon from '@lucide/svelte/icons/check';
  import DownloadIcon from '@lucide/svelte/icons/download';
  import { Button } from '$lib/components/ui/button';
  import { Input } from '$lib/components/ui/input';
  import { Switch } from '$lib/components/ui/switch';
  import {
    addMinionAccess,
    cancelMinionPairing,
    describe,
    fetchMinion,
    newMinionPairing,
    removeMinionAccess,
    renewMinionAccess,
    setMinionAccessConfirm,
    type MinionAccess,
    type MinionView,
  } from './api';
  import { copyText } from './clipboard';
  import { download } from './download';

  /**
   * How a client connects to this minion: the address clients use, the accesses with their tokens, the certificate,
   * the lines for clients, and the instructions for an AI agent.
   */
  interface Props {
    minion: MinionView;
    onChanged: (minion: MinionView | null) => void;
    onError: (error: string | null) => void;
  }

  let { minion, onChanged, onError }: Props = $props();

  let busy = $state(false);
  /** The accesses whose token is shown, by id. */
  let shown = $state<Record<string, boolean>>({});
  let copied = $state<string | null>(null);
  let client = $state<'claude' | 'codex'>('claude');
  let newName = $state('');
  /** The access the client lines are for, by id: the first if none chosen. */
  let chosen = $state<string | null>(null);

  const url = $derived(minion.address || minion.urls[0] || '');
  const others = $derived(minion.urls.filter((address) => address !== url));
  /**
   * The address's computer and port, as a name: two minions, or two SSH tunnels on one computer, get two, so that
   * their configurations live side by side, each with its own token.
   */
  const endpoint = $derived.by(() => {
    try {
      const address = new URL(url);
      return [address.hostname, address.port]
        .filter(Boolean)
        .join('-')
        .replace(/[^A-Za-z0-9]+/g, '-')
        .replace(/^-+|-+$/g, '')
        .toLowerCase();
    } catch {
      return '';
    }
  });
  /** A name for the server in the clients' configuration. */
  const name = $derived(endpoint ? `kelpy-${endpoint}` : 'kelpy-minion');
  /** The variable of the user's that holds the token for this minion. */
  const tokenVariable = $derived(
    endpoint ? `KELPY_MINION_TOKEN_${endpoint.toUpperCase().replace(/-/g, '_')}` : 'KELPY_MINION_TOKEN',
  );
  const access = $derived(minion.accesses.find((access) => access.id === chosen) ?? minion.accesses[0]);
  const claudeCode = $derived(
    `claude mcp add --scope user --transport http ${name} ${url} --header "Authorization: Bearer ${access?.token ?? '<token>'}"`,
  );
  const codex = $derived(`[mcp_servers.${name}]\nurl = "${url}"\nbearer_token_env_var = "${tokenVariable}"`);
  /** Where a pairing code is exchanged: the address clients use, at /pair. */
  const pairUrl = $derived.by(() => {
    try {
      const address = new URL(url);
      address.pathname = '/pair';
      return address.toString();
    } catch {
      return '';
    }
  });
  /** Where a file is uploaded for upload_file: the address clients use, at /upload. */
  const uploadUrl = $derived.by(() => {
    try {
      const address = new URL(url);
      address.pathname = '/upload';
      return address.toString();
    } catch {
      return '';
    }
  });
  let now = $state(Date.now() / 1000);
  $effect(() => {
    const clock = setInterval(() => (now = Date.now() / 1000), 5_000);
    return () => clearInterval(clock);
  });
  const pairing = $derived(minion.pairing && minion.pairing.expires_at > now ? minion.pairing : null);

  /** The wiki's guide for agents, as plain text they read well. */
  const AGENTS_GUIDE = 'https://raw.githubusercontent.com/wiki/Ryadel/Kelpy/Minion-mode-for-agents.md';

  /**
   * What an AI agent needs to set up its computer for this minion, and to work with it, to paste into its
   * conversation: written as the administrator speaking to it, with the CA (public) and the address clients use.
   * Never a token: the administrator sets it in a variable the agent does not read.
   */
  const instructions = $derived.by(() => {
    let server = 'the server';
    try {
      if (!minion.local) server = new URL(url).hostname;
    } catch {
      // The server, unnamed.
    }
    const certificate = minion.local
      ? [
          `1. Certificate: none. The minion serves plain HTTP on the server only; I reach it through an SSH tunnel that I open myself (ssh -L <local port>:127.0.0.1:${minion.port} <user>@<server>), and the address below goes through it.`,
        ]
      : minion.ca_pem
        ? [
            `1. Certificate: the minion's own CA, public, not a secret (SHA-256 ${minion.fingerprint}). Save it in my home folder as kelpy-minion-ca.pem, after the certificates already in that file if there is one. Make my client trust it at every start: on Windows, add it to my user's trusted roots (certutil -user -addstore Root "%USERPROFILE%\\kelpy-minion-ca.pem": Windows asks me to confirm), which Claude Code reads; otherwise set NODE_EXTRA_CA_CERTS (Claude Code) or CODEX_CA_CERTIFICATE (Codex) to the file, as variables of my user, not of this shell only.`,
            minion.ca_pem.trim(),
          ]
        : ['1. Certificate: from a public or organisation CA, nothing to trust.'];
    /** What curl needs to trust the minion for an upload: its own CA, as in step 1. */
    const uploadTrust =
      !minion.local && minion.ca_pem ? ' --cacert ~/kelpy-minion-ca.pem (and --ssl-no-revoke on Windows)' : '';
    return [
      `You can work on ${server} through Kelpy in Minion mode: Kelpy serves its tools for that computer over MCP (streamable HTTP) and carries out each of your calls there, under the access and approvals I set. The full guide for agents: ${AGENTS_GUIDE}`,
      '',
      `First, if Kelpy's tools for this server (the MCP server ${name}) are already in your session, skip the setup below and work.`,
      '',
      'Otherwise set up this computer, so that your client connects when it starts. Do not try to connect in this conversation: a client reads its MCP servers when it starts. Ask me which way: permanently, with an access of mine (steps 1 to 5), or for now only, with a pairing code (steps 1, P, 5).',
      ...certificate,
      `2. Address: ${url}`,
      `3. Token: I set it myself as the variable ${tokenVariable} of my user, from an access in Kelpy's console. You never see it: never ask for it, read it, print it or write it anywhere. Ask me to set it, and wait.`,
      `4. Register the server, its token read from that variable when the client connects. Claude Code: claude mcp add --scope user --transport http ${name} ${url} --header 'Authorization: Bearer \${${tokenVariable}}' (in single quotes, so that the shell leaves the variable to Claude Code). Codex, in ~/.codex/config.toml: [mcp_servers.${name}] with url = "${url}" and bearer_token_env_var = "${tokenVariable}".`,
      `P. For now only: ask me for a pairing code, which I make in Kelpy's console (valid 10 minutes, once). Send it with a POST of the JSON {"code": "<code>", "name": "<your client> on <this computer>"} to ${pairUrl} (with curl, trusting the certificate of step 1: --cacert, and on Windows --ssl-no-revoke). The answer's token works until Minion mode stops or I remove its access: register the server as in step 4 with that token written in the header, at --scope local, and nowhere else.`,
      '5. Tell me to start a new conversation, or to restart the client (in VS Code, all its windows) if a variable of my user changed. Then check with /mcp that the server is connected.',
      "If the minion answers that the client waits to be allowed, tell me: I allow it in Kelpy's console, then you connect again. A certificate error: tell me, with the address you used.",
      '',
      'Working:',
      "- Read the server's instructions as you connect: the computer, the account commands run as, how calls are approved, Kelpy's memory.",
      '- Give every call a short reason in my language. One call at a time.',
      "- Call through your client's MCP connection. If Kelpy's tools are not in your session, ask me to restart the client instead of calling the minion by hand; if you really must (curl, a script), give your client's own name in clientInfo with the version by-hand, never a name of your own.",
      '- A call may wait for my approval. One not finished within about 20 seconds answers "Not finished yet" with a ticket: call await_call with it until it gives the result. Never make the call again.',
      '- A denied call: do not ask for it again unless I tell you to.',
      `- To put a file of any kind on the server, binary included, never write its content in a call: upload it with curl --fail -T <local file> -H "Authorization: Bearer $${tokenVariable}" ${uploadUrl}${uploadTrust}, the token read from the variable by the shell, never printed; then call upload_file with the upload id it answers and the file's absolute path on the server.`,
    ].join('\n');
  });

  /** Runs `work`, then shows Minion mode as it is now. */
  async function act(work: () => Promise<unknown>) {
    busy = true;
    onError(null);
    try {
      await work();
      onChanged(await fetchMinion());
    } catch (reason: unknown) {
      onError(describe(reason));
    } finally {
      busy = false;
    }
  }

  const add = () =>
    act(async () => {
      const added = await addMinionAccess(newName);
      newName = '';
      chosen = added.id;
      shown = { ...shown, [added.id]: true };
    });

  function remove(access: MinionAccess) {
    if (!confirm(`Remove the access ${access.name}? Its clients are dropped, and its token lets nobody in.`)) return;
    void act(() => removeMinionAccess(access.id));
  }

  function renew(access: MinionAccess) {
    if (!confirm(`A new token for ${access.name}? Its clients are dropped, and need the new one.`)) return;
    void act(() => renewMinionAccess(access.id));
  }

  const setConfirm = (access: MinionAccess, on: boolean) => act(() => setMinionAccessConfirm(access.id, on));

  const pair = () => act(() => newMinionPairing());
  const voidPairing = () => act(() => cancelMinionPairing());

  function until(seconds: number): string {
    return new Date(seconds * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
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
    <span class="minion-label">Address clients use</span>
    <div class="flex min-w-0 items-center gap-1">
      <code class="minion-code min-w-0 flex-1 truncate" title={url}>{url}</code>
      {@render copyButton('address', url)}
    </div>
    {#if others.length > 0}
      <details class="minion-hint">
        <summary class="cursor-pointer">Other addresses of this computer</summary>
        {#each others as address (address)}
          <div class="flex min-w-0 items-center gap-1">
            <code class="minion-code min-w-0 flex-1 truncate" title={address}>{address}</code>
            {@render copyButton(address, address)}
          </div>
        {/each}
      </details>
    {/if}
    <p class="minion-hint">
      Through an SSH tunnel, or by a public address, choose it when you turn Minion mode on (Advanced).
    </p>
  </div>

  <div class="grid min-w-0 gap-1.5">
    <span class="minion-label">Accesses</span>
    {#each minion.accesses as access (access.id)}
      <div class="grid min-w-0 gap-1 rounded-md border px-2 py-1.5">
        <div class="flex min-w-0 items-center gap-1">
          <span class="min-w-0 flex-1 truncate font-medium" title={access.name}>{access.name}</span>
          {#if access.temporary}
            <span class="minion-hint shrink-0" title="Given for a pairing code: gone when Minion mode stops">temporary</span>
          {/if}
          <Button variant="ghost" size="sm" disabled={busy} title="A new token: its clients are dropped, and need it" onclick={() => renew(access)}>
            New token
          </Button>
          <Button variant="ghost" size="sm" disabled={busy} title="Remove: its clients are dropped" onclick={() => remove(access)}>
            Remove
          </Button>
        </div>
        <div class="flex min-w-0 items-center gap-1">
          <code class="minion-code min-w-0 flex-1 truncate">{shown[access.id] ? access.token : '•'.repeat(32)}</code>
          <Button variant="ghost" size="sm" onclick={() => (shown = { ...shown, [access.id]: !shown[access.id] })}>
            {shown[access.id] ? 'Hide' : 'Show'}
          </Button>
          {@render copyButton(`token of ${access.name}`, access.token)}
        </div>
        <label class="minion-hint flex items-center gap-2">
          <Switch
            checked={access.confirm}
            disabled={busy}
            aria-label={`Confirm each new client of ${access.name}`}
            onCheckedChange={(on) => setConfirm(access, on)}
          />
          Confirm each new client
        </label>
      </div>
    {/each}
    <form
      class="flex min-w-0 items-center gap-1"
      onsubmit={(event) => {
        event.preventDefault();
        if (newName.trim()) void add();
      }}
    >
      <Input class="h-8 min-w-0 flex-1" placeholder="New access, e.g. Office PC – Claude Code" maxlength={60} bind:value={newName} disabled={busy} />
      <Button type="submit" variant="outline" size="sm" disabled={busy || !newName.trim()}>Add</Button>
    </form>
    <p class="minion-hint">
      One for each computer and client: its token lets them in, and you remove or renew it alone. Kept at every start.
    </p>
  </div>

  <div class="grid min-w-0 gap-1">
    <span class="minion-label">Pairing code</span>
    {#if pairing}
      <div class="flex min-w-0 items-center gap-1">
        <code class="minion-code min-w-0 flex-1 text-base font-semibold tracking-widest">{pairing.code}</code>
        {@render copyButton('pairing code', pairing.code)}
        <Button variant="ghost" size="sm" disabled={busy} onclick={voidPairing}>Void</Button>
      </div>
      <p class="minion-hint">
        Until {until(pairing.expires_at)}, once: tell it to the client's user. A few wrong tries void it.
      </p>
    {:else}
      <div>
        <Button variant="outline" size="sm" disabled={busy} onclick={pair}>New pairing code</Button>
      </div>
    {/if}
    <p class="minion-hint">
      For a client to connect now without an access of its own: it exchanges the code once for a temporary access,
      listed above, gone when Minion mode stops.
    </p>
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
    <div class="flex flex-wrap items-center gap-1" role="tablist" aria-label="Client">
      <button type="button" role="tab" aria-selected={client === 'claude'} class="minion-tab" onclick={() => (client = 'claude')}>
        Claude Code
      </button>
      <button type="button" role="tab" aria-selected={client === 'codex'} class="minion-tab" onclick={() => (client = 'codex')}>
        Codex
      </button>
      {#if minion.accesses.length > 1}
        <select class="minion-hint ml-auto rounded border bg-transparent px-1" aria-label="Access" bind:value={chosen}>
          {#each minion.accesses as option (option.id)}
            <option value={option.id}>{option.name}</option>
          {/each}
        </select>
      {/if}
    </div>
    {#if client === 'claude'}
      <div class="flex min-w-0 items-start gap-1">
        <pre class="minion-code min-w-0 flex-1 overflow-x-auto whitespace-pre-wrap">{access && shown[access.id]
            ? claudeCode
            : claudeCode.replace(access?.token ?? '<token>', '<token>')}</pre>
        {@render copyButton('Claude Code command', claudeCode)}
      </div>
      <span class="minion-hint">With the token of {access?.name ?? 'an access'}: run it yourself, in a terminal.</span>
    {:else}
      <span class="minion-hint">In <code>~/.codex/config.toml</code>, with an access's token in <code>{tokenVariable}</code>:</span>
      <div class="flex min-w-0 items-start gap-1">
        <pre class="minion-code min-w-0 flex-1 overflow-x-auto">{codex}</pre>
        {@render copyButton('Codex configuration', codex)}
      </div>
    {/if}
  </div>
  <div class="grid min-w-0 gap-1">
    <div>
      <Button variant="outline" size="sm" onclick={() => copy('instructions', instructions)}>
        {#if copied === 'instructions'}<CheckIcon /> Copied{:else}<BotIcon /> Copy instructions for your agent{/if}
      </Button>
    </div>
    <p class="minion-hint">
      To paste into an AI agent's conversation: it sets up its computer for this minion, with the certificate and the
      address, and learns how to work with it (the
      <a class="underline underline-offset-2" href="https://github.com/Ryadel/Kelpy/wiki/Minion-mode-for-agents" target="_blank" rel="noreferrer"
        >guide for agents</a
      >). Never a token: you set it in the variable <code>{tokenVariable}</code> yourself, from an access.
    </p>
  </div>
</div>
