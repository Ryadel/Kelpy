<script lang="ts">
  import ChevronDownIcon from '@lucide/svelte/icons/chevron-down';
  import FilePenIcon from '@lucide/svelte/icons/file-pen';
  import { Button } from '$lib/components/ui/button';
  import { cn } from '$lib/utils';
  import OperationDialog from './OperationDialog.svelte';
  import { diffLine, diffLines } from './actions';
  import {
    acceptDifference,
    checkDifferences,
    describe,
    fetchDifferences,
    putBack,
    type Action,
    type Difference,
  } from './api';
  import { dateTime } from './dates';

  interface Props {
    differences: Difference[];
    /** The conversation shown: putting a file back is an operation in it. */
    sessionId: number;
    /** An operation ran: it joins the Command log. */
    onOperated: (action: Action) => void;
    /**
     * Reads the differences with `read` and shows them, or what `otherwise` gives should it fail, unless a read started
     * since, such as one after an event, was shown already.
     */
    read: (read: () => Promise<Difference[]>, otherwise?: () => Difference[]) => Promise<void>;
  }

  let { differences, sessionId, onOperated, read }: Props = $props();

  let open = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let putting = $state<Difference | null>(null);
  let dialog = $state(false);

  const kinds: Record<Difference['kind'], string> = { file: 'File', service: 'Service', package: 'Package' };
  /** What keeping it says, for its kind: a file is modified, a service or a package is in another state. */
  const keeping: Record<Difference['kind'], string> = {
    file: 'Keep modified file',
    service: 'Keep current state',
    package: 'Keep current state',
  };

  /** A digest is shortened; a state is shown as it is. */
  const shown = (state: string) => (state.startsWith('sha256:') ? `content ${state.slice(7, 19)}…` : state);

  /**
   * The differences as Kelpy has them now, after settling some: one found meanwhile stays listed. Without an answer,
   * those shown less the ones `settled`. Like every read of them, it does not put back a list older than one shown.
   */
  async function reread(settled: number[]) {
    await read(fetchDifferences, () => differences.filter((other) => !settled.includes(other.id)));
  }

  async function accept(difference: Difference) {
    busy = true;
    error = null;
    try {
      await acceptDifference(difference.id);
      await reread([difference.id]);
    } catch (reason: unknown) {
      error = describe(reason);
    } finally {
      busy = false;
    }
  }

  /**
   * Keeps every difference shown, as it is now, one after another: one that fails stops the rest. One found meanwhile
   * is not kept unseen: it stays listed.
   */
  async function keepAll() {
    busy = true;
    error = null;
    const settled: number[] = [];
    try {
      for (const difference of differences) {
        await acceptDifference(difference.id);
        settled.push(difference.id);
      }
    } catch (reason: unknown) {
      error = describe(reason);
    } finally {
      await reread(settled);
      busy = false;
    }
  }

  async function check() {
    busy = true;
    error = null;
    try {
      await read(checkDifferences);
    } catch (reason: unknown) {
      error = describe(reason);
    } finally {
      busy = false;
    }
  }

  function askPutBack(difference: Difference) {
    putting = difference;
    dialog = true;
  }
</script>

{#if differences.length > 0}
  <div class="mx-auto w-full max-w-conversation px-5 pt-3">
    <div class="bg-muted/40 rounded-xl border text-sm">
      <button
        type="button"
        class="flex w-full items-center gap-2 px-4 py-2.5 text-left"
        aria-expanded={open}
        onclick={() => (open = !open)}
      >
        <FilePenIcon class="text-muted-foreground size-4 shrink-0" />
        <span class="font-medium">Changed outside Kelpy</span>
        <span class="text-muted-foreground">
          {differences.length === 1
            ? 'One thing Kelpy changed was changed again since.'
            : `${differences.length} things Kelpy changed were changed again since.`}
        </span>
        <ChevronDownIcon class={cn('text-muted-foreground ml-auto size-4 shrink-0 transition-transform', open && 'rotate-180')} />
      </button>
      {#if open}
        <div class="max-h-[45vh] space-y-3 overflow-y-auto border-t px-4 py-3">
          <p class="text-muted-foreground text-xs">
            Someone or something changed these after Kelpy. Kelpy never reverts them by itself, and tells the AI model
            about them. Keep what is there now if the change was wanted: Kelpy then expects it. Revert to Kelpy's
            version writes it again, after a backup. The lines with <span class="font-mono">-</span> are Kelpy's
            version, those with <span class="font-mono">+</span> what is there now.
          </p>
          {#each differences as difference (difference.id)}
            <div class="bg-card rounded-lg border px-3 py-2.5">
              <div class="flex flex-wrap items-center gap-x-2 gap-y-1">
                <span class="text-muted-foreground text-xs">{kinds[difference.kind]}</span>
                <span class="min-w-0 font-mono text-xs [overflow-wrap:anywhere]">{difference.subject}</span>
                <span class="text-muted-foreground ml-auto text-xs">found {dateTime(difference.found_at)}</span>
              </div>
              {#if difference.diff}
                <pre class="bg-muted mt-2 max-h-60 overflow-auto rounded-lg py-1.5 font-mono text-xs">{#each diffLines(difference.diff) as line, index (index)}<span
                      class={cn('block px-3 whitespace-pre-wrap [overflow-wrap:anywhere]', diffLine(line))}>{line}</span
                    >{/each}</pre>
              {:else}
                <p class="mt-1.5 text-xs">
                  Expected <span class="font-mono">{shown(difference.expected)}</span>, found
                  <span class="font-mono">{shown(difference.found)}</span>.
                </p>
              {/if}
              <div class="mt-2 flex gap-2">
                <Button size="sm" variant="outline" disabled={busy} onclick={() => accept(difference)}>
                  {keeping[difference.kind]}
                </Button>
                {#if difference.can_put_back}
                  <Button size="sm" variant="outline" disabled={busy} onclick={() => askPutBack(difference)}>
                    Revert to Kelpy's version
                  </Button>
                {/if}
              </div>
            </div>
          {/each}
          <div class="flex flex-wrap items-center gap-3">
            {#if differences.length > 1}
              <Button size="sm" disabled={busy} onclick={keepAll}>Keep all</Button>
            {/if}
            <Button variant="link" size="sm" class="h-auto p-0 text-xs" disabled={busy} onclick={check}>Check again</Button>
            {#if error}<span class="text-destructive text-xs">{error}</span>{/if}
          </div>
        </div>
      {/if}
    </div>
  </div>
{/if}

{#if putting}
  {@const difference = putting}
  <OperationDialog
    bind:open={dialog}
    title="Revert to Kelpy's version?"
    confirm="Revert"
    operate={(fingerprint) => putBack(sessionId, difference.id, fingerprint)}
    onDone={(action) => {
      onOperated(action);
      if (action.state === 'done') {
        void reread([difference.id]);
      }
    }}
  />
{/if}
