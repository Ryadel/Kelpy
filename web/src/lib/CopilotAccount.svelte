<script lang="ts">
  import { onMount } from 'svelte';
  import BotIcon from '@lucide/svelte/icons/bot';
  import CheckIcon from '@lucide/svelte/icons/check';
  import CodeIcon from '@lucide/svelte/icons/code';
  import CopyIcon from '@lucide/svelte/icons/copy';
  import { Button } from '$lib/components/ui/button';
  import * as Dialog from '$lib/components/ui/dialog';
  import { Input } from '$lib/components/ui/input';
  import { Label } from '$lib/components/ui/label';
  import * as Select from '$lib/components/ui/select';
  import { Switch } from '$lib/components/ui/switch';
  import {
    describe,
    fetchCopilot,
    fetchCopilotModels,
    fetchCopilotPlan,
    signInToCopilot,
    signOutOfCopilot,
    type CopilotClient,
    type CopilotModel,
    type CopilotPlan,
    type CopilotStatus,
    type SignInMethod,
  } from './api';
  import { copyText } from './clipboard';
  import {
    allowancePercent,
    allowanceText,
    allowanceUnit,
    clientName,
    domainName,
    grouped,
    priceLabel,
    priceSentence,
    renews,
  } from './copilot';

  interface Props {
    /** The ways to sign in, in the order shown. */
    methods: SignInMethod<CopilotClient>[];
    /** The chosen model's id. */
    model: string;
    /** Whether a Copilot session is open, so that the model can be saved. */
    signedIn: boolean;
  }

  let { methods, model = $bindable(), signedIn = $bindable() }: Props = $props();

  let status = $state<CopilotStatus | null>(null);
  let models = $state<CopilotModel[]>([]);
  let plan = $state<CopilotPlan | null>(null);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  /** GitHub.com, or a GitHub Enterprise tenant on ghe.com, typed by the user. */
  let enterprise = $state(false);
  let tenant = $state('');
  /** The code being approved, and for whom, while a sign-in waits for it. */
  let code = $state<{ client: CopilotClient; url: string; userCode: string; qr: string; minutes: number } | null>(null);
  /** Whether the code was just copied: the button says so for a moment. */
  let codeCopied = $state(false);
  let waiting: AbortController | null = null;
  /**
   * The next sign-in stays across restarts. Turning it on opens `confirming`: the sign-in then stays on disk, usable by
   * whoever can read the Kelpy folder. Closing that without confirming turns it off again.
   */
  let keep = $state(false);
  let confirming = $state(false);

  const chosen = $derived(models.find((candidate) => candidate.id === model));
  const groups = $derived(grouped(models));
  const used = $derived(allowanceText(plan));
  const percent = $derived(allowancePercent(plan));
  const renewal = $derived(renews(plan?.resets ?? null));
  const domain = $derived(enterprise ? tenant.trim() : 'github.com');

  async function refresh() {
    try {
      status = await fetchCopilot();
      signedIn = status.signed_in !== null;
      if (!signedIn) {
        models = [];
        plan = null;
        return;
      }
      [models, plan] = await Promise.all([fetchCopilotModels(), fetchCopilotPlan().catch(() => null)]);
      if (!models.some((candidate) => candidate.id === model)) {
        model = models[0]?.id ?? '';
      }
    } catch (reason: unknown) {
      error = describe(reason);
    }
  }

  async function copyCode(userCode: string) {
    if (await copyText(userCode)) {
      codeCopied = true;
      setTimeout(() => (codeCopied = false), 2000);
    }
  }

  /** Asks GitHub for a code for `client`, shows it, and waits until it is approved on any device. */
  async function signIn(client: CopilotClient) {
    waiting?.abort();
    const controller = new AbortController();
    waiting = controller;
    busy = true;
    error = null;
    notice = null;
    try {
      await signInToCopilot(
        (event) => {
          if (event.type === 'code') {
            code = {
              client,
              url: event.verification_url,
              userCode: event.user_code,
              qr: event.qr,
              minutes: Math.round(event.expires_in / 60),
            };
          } else if (event.type === 'failed') {
            error = event.error;
          }
        },
        { client, domain, keep },
        controller.signal,
      );
      await refresh();
    } catch (reason: unknown) {
      if (!controller.signal.aborted) {
        error = describe(reason);
      }
    } finally {
      if (waiting === controller) {
        waiting = null;
        code = null;
        busy = false;
      }
    }
  }

  function closeConfirm(accepted: boolean) {
    keep = accepted;
    confirming = false;
  }

  async function signOut() {
    busy = true;
    error = null;
    notice = null;
    const where = status?.domain ?? 'github.com';
    try {
      const { forgotten } = await signOutOfCopilot();
      notice = forgotten
        ? `Signed out. GitHub still lists the sign-in under Settings, Applications, on ${where}: revoke it there to end it everywhere.`
        : 'Signed out. Kelpy could not delete data/copilot-session.toml in its home: delete it, or the next start signs in again.';
      await refresh();
    } catch (reason: unknown) {
      error = describe(reason);
    } finally {
      busy = false;
    }
  }

  onMount(() => {
    void refresh();
    // Closing the setup abandons a sign-in under way.
    return () => waiting?.abort();
  });
</script>

{#snippet option(candidate: CopilotModel)}
  <Select.Item value={candidate.id} label={candidate.name}>
    <span class="flex w-full justify-between gap-4">
      <span>{candidate.name}</span>
      <span class="text-muted-foreground tabular-nums">{priceLabel(candidate)}</span>
    </span>
  </Select.Item>
{/snippet}

{#if status === null}
  <p class="text-muted-foreground text-sm">Checking the sign-in…</p>
{:else if status.signed_in}
  <div class="grid gap-2">
    <Label for="copilot-model">Model</Label>
    <Select.Root type="single" value={model} onValueChange={(value) => (model = value)}>
      <Select.Trigger id="copilot-model" class="w-full">{chosen?.name ?? 'Choose a model'}</Select.Trigger>
      <Select.Content>
        {#if groups.included.length > 0}
          <Select.Group>
            <Select.GroupHeading>Included · no credits</Select.GroupHeading>
            {#each groups.included as candidate (candidate.id)}{@render option(candidate)}{/each}
          </Select.Group>
        {/if}
        {#if groups.priced.length > 0}
          <Select.Group>
            <Select.GroupHeading>Credits per million tokens, read / written</Select.GroupHeading>
            {#each groups.priced as candidate (candidate.id)}{@render option(candidate)}{/each}
          </Select.Group>
        {/if}
        {#if groups.multiplied.length > 0}
          <Select.Group>
            <Select.GroupHeading>Premium requests per request</Select.GroupHeading>
            {#each groups.multiplied as candidate (candidate.id)}{@render option(candidate)}{/each}
          </Select.Group>
        {/if}
        {#if groups.unpriced.length > 0}
          <Select.Group>
            <Select.GroupHeading>Price not listed</Select.GroupHeading>
            {#each groups.unpriced as candidate (candidate.id)}{@render option(candidate)}{/each}
          </Select.Group>
        {/if}
      </Select.Content>
    </Select.Root>
    {#if chosen}
      <p class="text-muted-foreground text-xs">{priceSentence(chosen)}</p>
    {/if}
  </div>
  {#if used}
    <div class="grid gap-1 rounded-md border p-3">
      <div class="flex justify-between gap-2 text-sm">
        <span>{allowanceUnit(plan)}</span>
        <span class="text-muted-foreground tabular-nums">{used}</span>
      </div>
      {#if percent !== null}
        <div class="bg-muted h-1.5 overflow-hidden rounded-full" role="presentation">
          <div class="bg-primary h-full" style:width={`${percent}%`}></div>
        </div>
      {/if}
      <p class="text-muted-foreground text-xs">
        {#if renewal}{renewal[0].toUpperCase()}{renewal.slice(1)}.{/if}
        A turn that runs tools reads the conversation again at each step.
      </p>
    </div>
  {/if}
  <div class="flex flex-wrap items-center justify-between gap-2 text-sm">
    <span class="text-muted-foreground truncate">
      Signed in as @{status.signed_in}
      ({clientName(status.client)} on {domainName(status.domain)})
      {status.kept ? '(saved - log out to clear)' : '(not saved - close to clear)'}
    </span>
    <Button type="button" variant="outline" size="sm" disabled={busy} onclick={signOut}>Sign out</Button>
  </div>
{:else}
  <div class="grid gap-2">
    <div class="flex flex-wrap gap-2" role="radiogroup" aria-label="Where GitHub is">
      <Button
        type="button"
        size="sm"
        variant={enterprise ? 'outline' : 'secondary'}
        role="radio"
        aria-checked={!enterprise}
        disabled={busy}
        onclick={() => (enterprise = false)}>GitHub.com</Button
      >
      <Button
        type="button"
        size="sm"
        variant={enterprise ? 'secondary' : 'outline'}
        role="radio"
        aria-checked={enterprise}
        disabled={busy}
        onclick={() => (enterprise = true)}>GitHub Enterprise (ghe.com)</Button
      >
    </div>
    {#if enterprise}
      <div class="grid gap-1">
        <Label for="copilot-tenant">Your enterprise's address</Label>
        <Input id="copilot-tenant" bind:value={tenant} placeholder="acme.ghe.com" autocomplete="off" disabled={busy} />
      </div>
    {/if}
  </div>
  <div class="grid gap-3 md:grid-cols-2">
    {#each methods as method (method.id)}
      <section class="grid content-start gap-2 rounded-md border p-3">
        <h3 class="flex items-center gap-2 text-sm font-medium">
          {#if method.id === 'vs-code'}
            <CodeIcon class="text-muted-foreground size-5" aria-hidden="true" />
          {:else}
            <BotIcon class="text-muted-foreground size-5" aria-hidden="true" />
          {/if}
          {method.name}
        </h3>
        <p class="text-xs">Recommended {method.recommended}</p>
        <p class="text-muted-foreground text-xs"><span class="text-foreground">Pros.</span> {method.pros}</p>
        <p class="text-muted-foreground text-xs"><span class="text-foreground">Cons.</span> {method.cons}</p>

        {#if code?.client === method.id}
          <div class="grid justify-items-center gap-2 pt-1 text-center">
            <img
              class="size-36 rounded bg-white p-1"
              src={`data:image/svg+xml;charset=utf-8,${encodeURIComponent(code.qr)}`}
              alt={`QR code of ${code.url}`}
            />
            <p class="text-xs">
              Open <a class="underline" href={code.url} target="_blank" rel="noreferrer">{code.url}</a> on any device,
              sign in to GitHub and enter:
            </p>
            <div class="flex items-center gap-1">
              <p class="font-mono text-lg tracking-widest">{code.userCode}</p>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                aria-label="Copy the code"
                onclick={() => copyCode(code?.userCode ?? '')}
              >
                {#if codeCopied}<CheckIcon class="size-4" />Copied{:else}<CopyIcon class="size-4" />Copy{/if}
              </Button>
            </div>
            <p class="text-muted-foreground text-xs">
              The code expires in {code.minutes} minutes. This page continues by itself.
            </p>
            <Button type="button" variant="outline" size="sm" onclick={() => waiting?.abort()}>Cancel</Button>
          </div>
        {:else}
          <Button
            type="button"
            class="mt-1"
            disabled={busy || (enterprise && tenant.trim() === '')}
            onclick={() => signIn(method.id)}>Get a code</Button
          >
        {/if}
      </section>
    {/each}
  </div>
  <div class="grid gap-1">
    <div class="flex items-center gap-2">
      <Switch id="copilot-keep" bind:checked={keep} onCheckedChange={(on) => (confirming = on)} disabled={busy} />
      <Label for="copilot-keep" class="font-normal">Save the sign-in on this computer</Label>
    </div>
    <p class="text-muted-foreground text-xs">
      Recommended off: Kelpy then asks to sign in after each restart. Leave it off on a server you hand over to others.
    </p>
  </div>
{/if}
<!-- Escape, the overlay and the close button count as Cancel; after a choice `confirming` is already false. -->
<Dialog.Root open={confirming} onOpenChange={(open) => !open && confirming && closeConfirm(false)}>
  <Dialog.Content class="sm:max-w-md">
    <Dialog.Header>
      <Dialog.Title>Save the sign-in on this computer?</Dialog.Title>
      <Dialog.Description>
        Kelpy saves the GitHub sign-in in its folder, in <code>data/</code>, readable only by your user. Anyone who
        can read that folder as you or as an administrator can use your Copilot plan until you sign out and revoke it
        in GitHub's settings.
      </Dialog.Description>
    </Dialog.Header>
    <Dialog.Footer>
      <Button type="button" variant="outline" onclick={() => closeConfirm(false)}>Cancel</Button>
      <Button type="button" onclick={() => closeConfirm(true)}>Save</Button>
    </Dialog.Footer>
  </Dialog.Content>
</Dialog.Root>
{#if notice}
  <p class="text-muted-foreground text-sm">{notice}</p>
{/if}
{#if error}
  <p class="text-destructive text-sm" role="alert">{error}</p>
{/if}
