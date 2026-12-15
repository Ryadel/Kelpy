<script lang="ts">
  import CopyIcon from '@lucide/svelte/icons/copy';
  import BotIcon from '@lucide/svelte/icons/bot';
  import CheckIcon from '@lucide/svelte/icons/check';
  import DownloadIcon from '@lucide/svelte/icons/download';
  import PlusIcon from '@lucide/svelte/icons/plus';
  import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';
  import Trash2Icon from '@lucide/svelte/icons/trash-2';
  import { Button } from '$lib/components/ui/button';
  import * as Dialog from '$lib/components/ui/dialog';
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
  let newName = $state('');
  /** Whether the dialog that adds an access token is open. */
  let adding = $state(false);
  /** Whether the dialog that makes a pairing code is open. */
  let pairingDialog = $state(false);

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
      adding = false;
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

  const pair = () =>
    act(async () => {
      await newMinionPairing();
      pairingDialog = false;
    });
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

<section class="minion-card">
  <h2 class="minion-heading">Connect</h2>
  <div class="grid min-w-0 gap-3 text-sm">
    <div class="grid min-w-0 gap-2">
      <Button class="minion-button h-9 justify-self-center px-5" onclick={() => copy('instructions', instructions)}>
        {#if copied === 'instructions'}<CheckIcon /> Copied{:else}<BotIcon /> Copy instructions for your agent{/if}
      </Button>
      <p class="minion-hint text-center">
        Paste into an AI agent's conversation to set up a secure connection with this minion and explain how to work
        with it (see
        <a class="underline underline-offset-2" href="https://github.com/Ryadel/Kelpy/wiki/Minion-mode-for-agents" target="_blank" rel="noreferrer"
          >guide for agents</a
        >). Alternatively,
        <a class="underline underline-offset-2" href="https://github.com/Ryadel/Kelpy/wiki/Minion-mode#connecting-a-client" target="_blank" rel="noreferrer"
          >set it up by hand</a
        >.
      </p>
    </div>

    <div class="grid min-w-0 gap-1">
      <span class="minion-label">Minion URL</span>
      <div class="flex min-w-0 items-center gap-1">
        <code class="minion-code min-w-0 flex-1 truncate" title={url}>{url}</code>
        {@render copyButton('address', url)}
      </div>
      {#if others.length > 0}
        <details class="minion-hint">
          <summary class="cursor-pointer">Other URLs of this computer</summary>
          {#each others as address (address)}
            <div class="flex min-w-0 items-center gap-1">
              <code class="minion-code min-w-0 flex-1 truncate" title={address}>{address}</code>
              {@render copyButton(address, address)}
            </div>
          {/each}
        </details>
      {/if}
    </div>

    <div class="flex min-w-0 items-center justify-between gap-2">
      <span class="min-w-0" title={minion.local ? undefined : `SHA-256 ${minion.fingerprint}`}>
        <span class="minion-label">Certificate</span>
        <span class="minion-hint">· {minion.local ? 'none (SSH tunnel)' : minion.ca_pem ? 'self-signed' : 'your own'}</span>
      </span>
      {#if !minion.local && minion.ca_pem}
        {@const pem = minion.ca_pem}
        <div class="flex shrink-0 items-center gap-1">
          <Button variant="outline" size="sm" title="Copy the minion's CA, as PEM" onclick={() => copy('certificate', pem)}>
            {#if copied === 'certificate'}<CheckIcon /> Copied{:else}<CopyIcon /> Copy{/if}
          </Button>
          <Button
            variant="outline"
            size="sm"
            title="Download the minion's CA, as kelpy-minion-ca.pem"
            onclick={() => download('kelpy-minion-ca.pem', pem, 'application/x-pem-file')}
          >
            <DownloadIcon /> Download
          </Button>
        </div>
      {/if}
    </div>
  </div>
</section>

<section class="minion-card">
  <div class="minion-heading items-center">
    <h2>Access tokens <span class="minion-hint font-normal">· reusable</span></h2>
    <Button variant="outline" size="sm" disabled={busy} onclick={() => ((newName = ''), (adding = true))}>
      <PlusIcon /> Add new
    </Button>
  </div>
  <div class="grid min-w-0 gap-1.5 text-sm">
    {#each minion.accesses as access (access.id)}
      <div class="grid min-w-0 gap-1 rounded-md border px-2 py-1.5">
        <div class="flex min-w-0 items-center gap-1">
          <span class="minion-label min-w-0 flex-1 truncate" title={access.name}>{access.name}</span>
          {#if access.temporary}
            <span class="minion-hint shrink-0" title="Given for a pairing code: gone when Minion mode stops">temporary</span>
          {/if}
          <Button
            variant="outline"
            size="icon-sm"
            disabled={busy}
            aria-label={`Renew the token of ${access.name}`}
            title="Renew the token: its clients are dropped, and need the new one"
            onclick={() => renew(access)}
          >
            <RefreshCwIcon />
          </Button>
          <Button
            variant="destructive"
            size="icon-sm"
            disabled={busy}
            aria-label={`Remove ${access.name}`}
            title="Remove: its clients are dropped"
            onclick={() => remove(access)}
          >
            <Trash2Icon />
          </Button>
        </div>
        <div class="flex min-w-0 items-center gap-1">
          <code class="minion-code min-w-0 flex-1 truncate">{shown[access.id] ? access.token : '•'.repeat(32)}</code>
          <Button variant="outline" size="sm" class="w-14" onclick={() => (shown = { ...shown, [access.id]: !shown[access.id] })}>
            {shown[access.id] ? 'Hide' : 'Show'}
          </Button>
          {@render copyButton(`token of ${access.name}`, access.token)}
        </div>
        <label class="minion-hint flex items-center gap-2">
          <Switch
            checked={access.confirm}
            disabled={busy}
            aria-label={`Manually confirm each client of ${access.name}`}
            onCheckedChange={(on) => setConfirm(access, on)}
          />
          Manually confirm each client
        </label>
      </div>
    {/each}
  </div>
</section>

<section class="minion-card">
  <div class="minion-heading items-center">
    <h2>Pairing codes <span class="minion-hint font-normal">· single use</span></h2>
    <Button variant="outline" size="sm" disabled={busy} onclick={() => (pairingDialog = true)}>
      <PlusIcon /> Add new
    </Button>
  </div>
  <div class="grid min-w-0 gap-1 text-sm">
    {#if pairing}
      <div class="rounded-md border px-2 py-1.5">
        <div class="flex min-w-0 items-center gap-1">
          <code class="minion-code min-w-0 flex-1 text-base font-semibold tracking-widest">{pairing.code}</code>
          <span class="minion-hint shrink-0" title="Valid once; a few wrong tries void it">expires at {until(pairing.expires_at)}</span>
          {@render copyButton('pairing code', pairing.code)}
          <Button
            variant="destructive"
            size="icon-sm"
            disabled={busy}
            aria-label="Void the pairing code"
            title="Void: it lets nobody in"
            onclick={voidPairing}
          >
            <Trash2Icon />
          </Button>
        </div>
      </div>
    {:else}
      <p class="minion-hint">None</p>
    {/if}
  </div>
</section>

<Dialog.Root bind:open={adding}>
  <Dialog.Content class="sm:max-w-lg">
    <Dialog.Header>
      <Dialog.Title>New access token</Dialog.Title>
      <Dialog.Description>
        A token lets one computer or client connect to this minion. Make one for each: if one is lost or leaks, you
        renew or remove it alone, and the others keep connecting.
      </Dialog.Description>
    </Dialog.Header>
    <form
      class="grid gap-3"
      onsubmit={(event) => {
        event.preventDefault();
        if (newName.trim()) void add();
      }}
    >
      <label class="grid gap-1 text-sm">
        <span class="font-medium">Name</span>
        <Input placeholder="e.g. Office PC – Claude Code" maxlength={60} bind:value={newName} disabled={busy} />
        <span class="text-muted-foreground text-xs">Which computer, and which client: it shows on each client it lets in.</span>
      </label>
      <ul class="text-muted-foreground grid list-disc gap-1 pl-5 text-xs">
        <li>Give the token to that client only. For an AI agent, set it yourself in its variable, such as
          <code>{tokenVariable}</code>: never paste it in the agent's conversation.</li>
        <li><RefreshCwIcon class="inline size-3.5 align-[-2px]" /> renews its token: the clients that came in with it are dropped and need the new one.
          The bin removes it, with the same effect.</li>
        <li>Kept across restarts, unlike the access a pairing code gives, which ends when Minion mode stops.</li>
        <li>To be asked about each client that comes in with it, turn on <i>Manually confirm each client</i> on it.</li>
      </ul>
      <Dialog.Footer>
        <Button type="button" variant="outline" onclick={() => (adding = false)}>Cancel</Button>
        <Button type="submit" disabled={busy || !newName.trim()}>Add</Button>
      </Dialog.Footer>
    </form>
  </Dialog.Content>
</Dialog.Root>

<Dialog.Root bind:open={pairingDialog}>
  <Dialog.Content class="sm:max-w-lg">
    <Dialog.Header>
      <Dialog.Title>New pairing code</Dialog.Title>
      <Dialog.Description>
        A code lets a client connect now, without an access token of its own: you tell it to the client's user, and the
        client exchanges it once for a temporary access token.
      </Dialog.Description>
    </Dialog.Header>
    <ul class="text-muted-foreground grid list-disc gap-1 pl-5 text-xs">
      <li>Valid 10 minutes, once. A few wrong tries void it.</li>
      <li>The access token it gives shows in <i>Access tokens</i>, marked temporary, and ends when Minion mode stops,
        or when you remove it.</li>
      <li>One code waits at a time: a new one replaces the one waiting{pairing ? ` (${pairing.code})` : ''}.</li>
      <li>For a client that connects at every start, add an access token instead.</li>
    </ul>
    <Dialog.Footer>
      <Button variant="outline" onclick={() => (pairingDialog = false)}>Cancel</Button>
      <Button disabled={busy} onclick={pair}>Make the code</Button>
    </Dialog.Footer>
  </Dialog.Content>
</Dialog.Root>
