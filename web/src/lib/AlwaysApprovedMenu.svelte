<script lang="ts">
  import ChevronDownIcon from '@lucide/svelte/icons/chevron-down';
  import ShieldCheckIcon from '@lucide/svelte/icons/shield-check';
  import * as DropdownMenu from '$lib/components/ui/dropdown-menu';
  import type { AlwaysApproved } from './api';

  interface Props {
    /** The kinds of risk the conversation always approves, oldest first. */
    always: AlwaysApproved[];
    /** Revokes one: its commands ask again. */
    onRevoke: (risk: string) => void;
  }

  let { always, onRevoke }: Props = $props();

  const time = (seconds: number) =>
    new Date(seconds * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  const times = (count: number) => (count === 1 ? 'once' : `${count} times`);
</script>

<!-- What this conversation runs without asking, beside its modes: in sight, and revocable. -->
<DropdownMenu.Root>
  <DropdownMenu.Trigger>
    {#snippet child({ props })}
      <button
        {...props}
        type="button"
        title="What this conversation always approves: those commands run without asking."
        class="border-primary/40 bg-primary/15 text-primary hover:bg-primary/25 inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-[13px]"
      >
        <ShieldCheckIcon class="size-4" />
        {always.length} always approved
        <ChevronDownIcon class="size-3.5" />
      </button>
    {/snippet}
  </DropdownMenu.Trigger>
  <DropdownMenu.Content align="end" class="w-96 max-w-[calc(100vw-1rem)] p-1.5">
    <DropdownMenu.Label class="text-muted-foreground px-2.5 text-xs font-normal">
      Always approved in this conversation
    </DropdownMenu.Label>
    {#each always as approved (approved.risk)}
      <div class="flex items-start gap-3 px-2.5 py-2">
        <div class="grid min-w-0 flex-1 gap-0.5">
          <span class="font-medium">{approved.label}</span>
          <span class="text-muted-foreground text-xs">
            Approved at {time(approved.approved_at)}{approved.ran > 0
              ? ` · ran ${times(approved.ran)} without asking`
              : ''}
          </span>
        </div>
        <button
          type="button"
          class="text-muted-foreground hover:text-foreground shrink-0 text-sm underline underline-offset-2"
          onclick={() => onRevoke(approved.risk)}
        >
          Revoke
        </button>
      </div>
    {/each}
    <DropdownMenu.Separator />
    <p class="text-muted-foreground px-2.5 py-1.5 text-xs leading-snug">Other reasons to ask still ask.</p>
  </DropdownMenu.Content>
</DropdownMenu.Root>
