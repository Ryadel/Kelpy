<script lang="ts">
  // The Copilot plan behind the conversation, in the provider's popover: who is signed in, what the model costs, and
  // what is left of the month. Read when the popover opens.
  import { onMount } from 'svelte';
  import { fetchCopilot, fetchCopilotModels, fetchCopilotPlan, type CopilotModel, type CopilotPlan } from './api';
  import { allowanceText, allowanceUnit, priceSentence, renews } from './copilot';

  interface Props {
    /** The configured model's id. */
    model: string;
  }

  let { model }: Props = $props();

  let login = $state<string | null>(null);
  let chosen = $state<CopilotModel | null>(null);
  let plan = $state<CopilotPlan | null>(null);

  const used = $derived(allowanceText(plan));
  const renewal = $derived(renews(plan?.resets ?? null));

  onMount(() => {
    // Best effort: the popover works without these details.
    void fetchCopilot()
      .then((status) => (login = status.signed_in))
      .catch(() => {});
    void fetchCopilotModels()
      .then((models) => (chosen = models.find((candidate) => candidate.id === model) ?? null))
      .catch(() => {});
    void fetchCopilotPlan()
      .then((read) => (plan = read))
      .catch(() => {});
  });
</script>

<div class="text-muted-foreground grid gap-1 px-2.5 pt-2 text-xs">
  {#if login}<p><span class="text-foreground">GitHub Copilot</span> · @{login}</p>{/if}
  {#if chosen}
    <p>{priceSentence(chosen)} A turn that runs tools reads the conversation again at each step.</p>
  {/if}
  {#if used}
    <p>{allowanceUnit(plan)}: {used}{renewal ? `; ${renewal}` : ''}.</p>
  {/if}
</div>
